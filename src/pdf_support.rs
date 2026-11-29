
use super::*;

/// Nesting cap for `[...]`/`<<...>>`/indirect-resolution chains. PDF
/// structures are shallow by construction (a handful of levels from
/// trailer to page content); anything deeper is corrupt or
/// adversarial, never a real file - the same "bounded, never
/// stack-permitting" contract every other nested format's own depth
/// guard in this project already keeps.
const MAX_PDF_DEPTH: usize = 64;

/// Cycle/depth guard for Form XObject recursion (`/Do` invoking a
/// nested content stream inside another, itself possibly invoking a
/// further one) - a document's own Form nesting is shallow by
/// construction (an e-signature caption overlay is one level deep,
/// most real files are zero), so this is generous headroom against a
/// genuinely malformed or adversarially self-referencing XObject,
/// not a limit any real file should ever approach.
const MAX_XOBJECT_DEPTH: usize = 16;

/// Which resource scope a cached, already-built `PdfFont` belongs to.
/// The same short name (`/F1`) can mean a completely different
/// font object depending on which resource dictionary resolved it,
/// so the page index alone stops being a safe cache key once a Form
/// XObject's own, independent `/Resources` enters the picture (see
/// `render_content_text`). Every Form XObject invocation gets its
/// own fresh scope - its page plus a per-page running counter -
/// rather than tracking the XObject's own real object identity:
/// simpler, at the honest cost of never sharing a built font across
/// two invocations of the identical XObject, a minor performance
/// tradeoff. The page is part of the key because the font cache
/// lives for the whole document while the counter restarts on every
/// page: keyed by the counter alone, the first Form on page 14 reused
/// fonts built for the first Form on page 3, so a real slide deck's
/// later slides decoded their own `/F3` through an earlier slide's
/// entirely different `/F3`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FontScope {
    Page(usize),
    XObject { page: usize, invocation: u32 },
}

/// Hand-rolled MD5 (RFC 1321) and RC4, plus AES-128 decrypt-only (the
/// straightforward FIPS-197 Inverse Cipher, no key-schedule
/// optimization needed since this project never encrypts) - the three
/// primitives the PDF Standard Security Handler's classic (`/V`
/// 1/2/4, `/R` 2/3/4) key derivation and object decryption need.
/// Every constant and algorithm here is a direct, well-known,
/// published construction (RFC 1321's own per-round shift/constant
/// tables, RC4's own two-phase KSA/PRGA, FIPS-197's own S-box/
/// round-constant tables) - verified against Python's `hashlib`/
/// `pycryptodome` on known reference vectors (RFC 1321's own MD5
/// test suite, a standard RC4 "Key"/"Plaintext" vector, and FIPS-197
/// Appendix B's own AES-128 worked example) before being trusted,
/// the same "verify before relying on it" discipline every other
/// hand-rolled hash/cipher in this project already follows.
mod pdf_crypto {
    use super::*;

    /// RFC 1321 3.4's per-round left-rotate amounts, one set of 16 per
    /// round (repeated for the round they apply to, laid out flat).
    const MD5_SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];

    /// RFC 1321's own `T[i] = floor(2^32 * abs(sin(i + 1)))` table,
    /// quoted directly from the RFC rather than recomputed - the RFC
    /// itself gives all 64 values as literal hex constants.
    const MD5_K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    /// MD5 over an arbitrary-length message - padding (a mandatory
    /// `0x80` byte, zero-fill, then the original bit length as a
    /// little-endian `u64`) plus the standard four-round compression
    /// function, straight from RFC 1321 3.3/3.4.
    pub(super) fn md5(message: &[u8]) -> [u8; 16] {
        let mut a0: u32 = 0x67452301;
        let mut b0: u32 = 0xefcdab89;
        let mut c0: u32 = 0x98badcfe;
        let mut d0: u32 = 0x10325476;

        let bit_len = (message.len() as u64).wrapping_mul(8);
        let mut padded = message.to_vec();
        padded.push(0x80);
        while padded.len() % 64 != 56 {
            padded.push(0);
        }
        padded.extend_from_slice(&bit_len.to_le_bytes());

        for block in 0..padded.len() / 64 {
            let chunk = &padded[block * 64..block * 64 + 64];
            let mut m = [0u32; 16];
            for (i, word) in m.iter_mut().enumerate() {
                *word = u32::from_le_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
            for i in 0..64 {
                let (f, g) = match i {
                    0..=15 => ((b & c) | (!b & d), i),
                    16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let f = f.wrapping_add(a).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
                a = d;
                d = c;
                c = b;
                b = b.wrapping_add(f.rotate_left(MD5_SHIFTS[i]));
            }
            a0 = a0.wrapping_add(a);
            b0 = b0.wrapping_add(b);
            c0 = c0.wrapping_add(c);
            d0 = d0.wrapping_add(d);
        }

        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&a0.to_le_bytes());
        out[4..8].copy_from_slice(&b0.to_le_bytes());
        out[8..12].copy_from_slice(&c0.to_le_bytes());
        out[12..16].copy_from_slice(&d0.to_le_bytes());
        out
    }

    /// RC4: a 256-byte permutation initialized from `key` (the
    /// key-scheduling algorithm, repeating the key as many times as
    /// needed), then XORed with a keystream generated one byte at a
    /// time (the pseudo-random generation algorithm) - symmetric, so
    /// this same function is both RC4's own encrypt and decrypt.
    pub(super) fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
        let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
        let mut j: u8 = 0;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len().max(1)]);
            s.swap(i, j as usize);
        }
        let mut out = Vec::with_capacity(data.len());
        let (mut i, mut j) = (0u8, 0u8);
        for &byte in data {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            let k = s[(s[i as usize].wrapping_add(s[j as usize])) as usize];
            out.push(byte ^ k);
        }
        out
    }

    /// FIPS 180-4's SHA-256 round constants (`K`, the first 32 bits
        /// of the fractional parts of the cube roots of the first 64
        /// primes) - computed independently (a small standalone Python
        /// script, arbitrary-precision cube roots via `sympy`) rather
        /// than transcribed from a reference table, the same "verify the
        /// constants, don't just copy them" discipline this project's
        /// zstd/Brotli hand-rolls already used for their own tables.
        #[rustfmt::skip]
        const SHA256_K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];

    /// FIPS 180-4's SHA-256 (needed both as one of the PDF `/R` 6
    /// "hardened hash" branch functions and as its own initial
    /// round) - the standard 32-bit-word, 64-round Merkle-Damgard
    /// construction.
    pub(super) fn sha256(message: &[u8]) -> [u8; 32] {
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let bit_len = (message.len() as u64).wrapping_mul(8);
        let mut padded = message.to_vec();
        padded.push(0x80);
        while padded.len() % 64 != 56 {
            padded.push(0);
        }
        padded.extend_from_slice(&bit_len.to_be_bytes());

        for block in 0..padded.len() / 64 {
            let chunk = &padded[block * 64..block * 64 + 64];
            let mut w = [0u32; 64];
            for (i, word) in w.iter_mut().take(16).enumerate() {
                *word = u32::from_be_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ (!e & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(SHA256_K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }
        let mut out = [0u8; 32];
        for (i, word) in h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    /// FIPS 180-4's SHA-512 round constants (`K`, the first 64 bits
        /// of the fractional parts of the cube roots of the first 80
        /// primes) - computed the same independently-verified way as
        /// `SHA256_K` above, not transcribed.
        #[rustfmt::skip]
        const SHA512_K: [u64; 80] = [
            0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
            0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
            0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
            0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
            0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
            0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
            0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
            0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
            0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
            0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
            0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
            0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
            0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
            0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
            0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
            0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
            0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
            0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
            0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
            0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
        ];

    /// The SHA-512 compression function, shared by `sha512` and
    /// `sha384` (RFC 6234/FIPS 180-4: SHA-384 is exactly SHA-512
    /// with a different initial `H` and its output truncated to the
    /// first 384 of 512 bits) - the standard 64-bit-word, 80-round
    /// Merkle-Damgard construction, structurally identical to
    /// SHA-256 above just at double the word width and round count.
    fn sha512_compress(message: &[u8], h_init: [u64; 8]) -> [u64; 8] {
        let mut h = h_init;
        let bit_len = (message.len() as u128).wrapping_mul(8);
        let mut padded = message.to_vec();
        padded.push(0x80);
        while padded.len() % 128 != 112 {
            padded.push(0);
        }
        padded.extend_from_slice(&bit_len.to_be_bytes());

        for block in 0..padded.len() / 128 {
            let chunk = &padded[block * 128..block * 128 + 128];
            let mut w = [0u64; 80];
            for (i, word) in w.iter_mut().take(16).enumerate() {
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&chunk[i * 8..i * 8 + 8]);
                *word = u64::from_be_bytes(bytes);
            }
            for i in 16..80 {
                let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
                let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..80 {
                let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
                let ch = (e & f) ^ (!e & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(SHA512_K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }
        h
    }

    pub(super) fn sha512(message: &[u8]) -> [u8; 64] {
        let h = sha512_compress(
            message,
            [
                0x6a09e667f3bcc908,
                0xbb67ae8584caa73b,
                0x3c6ef372fe94f82b,
                0xa54ff53a5f1d36f1,
                0x510e527fade682d1,
                0x9b05688c2b3e6c1f,
                0x1f83d9abfb41bd6b,
                0x5be0cd19137e2179,
            ],
        );
        let mut out = [0u8; 64];
        for (i, word) in h.iter().enumerate() {
            out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub(super) fn sha384(message: &[u8]) -> [u8; 48] {
        let h = sha512_compress(
            message,
            [
                0xcbbb9d5dc1059ed8,
                0x629a292a367cd507,
                0x9159015a3070dd17,
                0x152fecd8f70e5939,
                0x67332667ffc00b31,
                0x8eb44a8768581511,
                0xdb0c2e0d64f98fa7,
                0x47b5481dbefa4fa4,
            ],
        );
        let mut out = [0u8; 48];
        for (i, word) in h.iter().take(6).enumerate() {
            out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    /// FIPS-197's own forward S-box (Table 4).
        #[rustfmt::skip]
        const SBOX: [u8; 256] = [
            0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
            0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
            0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
            0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
            0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
            0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
            0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
            0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
            0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
            0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
            0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
            0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
            0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
            0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
            0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
            0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
        ];

    /// FIPS-197's own inverse S-box (Table 6), derived once as the
    /// forward table's own permutation-inverse - `INV_SBOX[SBOX[x]]
    /// == x` for every byte, checked directly by this module's own
    /// unit test rather than assumed from the derivation.
    fn inv_sbox() -> [u8; 256] {
        let mut inv = [0u8; 256];
        for (i, &s) in SBOX.iter().enumerate() {
            inv[s as usize] = i as u8;
        }
        inv
    }

    /// FIPS-197 Table 5's round constants (`Rcon[i]`, `i` 1-based) -
    /// 14 rounds is the most any key size this project supports
    /// (`Nk = 8`, AES-256) ever needs.
    const RCON: [u8; 14] = [
        0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36, 0x6c, 0xd8, 0xab, 0x4d,
    ];

    /// FIPS-197 5.2's `KeyExpansion`, generalized over `Nk` (4 for
    /// AES-128, 8 for AES-256 - the two key sizes the PDF Standard
    /// Security Handler ever actually uses; `Nk = 6`/AES-192 falls
    /// out of the same general algorithm but nothing in this project
    /// ever needs it). Produces `4*(Nr+1)` round-key words, where
    /// `Nr` equals `Nk` plus 6 per the spec's own table. The one
    /// real branch beyond AES-128's own shape: `Nk = 8` applies a
    /// plain `SubWord` (no rotation, no round constant) at the extra
    /// `i % Nk == 4` boundary FIPS-197 5.2 calls out specifically
    /// for larger keys.
    fn key_expansion(key: &[u8]) -> Vec<[u8; 4]> {
        let nk = key.len() / 4;
        let nr = nk + 6;
        let total_words = 4 * (nr + 1);
        let mut w: Vec<[u8; 4]> = Vec::with_capacity(total_words);
        for i in 0..nk {
            w.push([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
        }
        for i in nk..total_words {
            let mut temp = w[i - 1];
            if i % nk == 0 {
                temp = [temp[1], temp[2], temp[3], temp[0]];
                for b in &mut temp {
                    *b = SBOX[*b as usize];
                }
                temp[0] ^= RCON[i / nk - 1];
            } else if nk > 6 && i % nk == 4 {
                for b in &mut temp {
                    *b = SBOX[*b as usize];
                }
            }
            w.push([
                w[i - nk][0] ^ temp[0],
                w[i - nk][1] ^ temp[1],
                w[i - nk][2] ^ temp[2],
                w[i - nk][3] ^ temp[3],
            ]);
        }
        w
    }

    /// GF(2^8) multiplication under AES's own reduction polynomial
    /// (`x^8 + x^4 + x^3 + x + 1`) - the "Russian peasant" carry-less
    /// multiply-and-reduce shared by every fixed multiplier
    /// `InvMixColumns` needs (0x09, 0x0b, 0x0d, 0x0e).
    fn gmul(mut a: u8, mut b: u8) -> u8 {
        let mut p = 0u8;
        for _ in 0..8 {
            if b & 1 != 0 {
                p ^= a;
            }
            let hi = a & 0x80;
            a <<= 1;
            if hi != 0 {
                a ^= 0x1b;
            }
            b >>= 1;
        }
        p
    }

    /// Shared column-major `AddRoundKey` (FIPS-197 5.1.4) - identical
    /// for both the forward `Cipher` and the `InvCipher` below, the
    /// one step neither direction changes.
    fn add_round_key(state: &mut [u8; 16], round_keys: &[[u8; 4]], round: usize) {
        for c in 0..4 {
            for r in 0..4 {
                state[r + 4 * c] ^= round_keys[round * 4 + c][r];
            }
        }
    }

    /// FIPS-197 5.3's straightforward Inverse Cipher (not the
    /// "Equivalent Inverse Cipher" variant - this project only ever
    /// decrypts a stream/string's own content, so there's no
    /// encryption-side reuse to optimize for), generalized over
    /// `Nr` (derived from `round_keys.len()`, 10 for AES-128, 14 for
    /// AES-256 - the two key sizes the PDF Standard Security Handler
    /// ever actually uses). `state` is one 16-byte block, column-
    /// major per the spec's own layout (`state[r + 4c]`).
    fn inv_cipher_block(state: &mut [u8; 16], round_keys: &[[u8; 4]]) {
        let nr = round_keys.len() / 4 - 1;
        let inv_sbox = inv_sbox();
        let inv_shift_rows = |state: &mut [u8; 16]| {
            for r in 1..4 {
                let mut row = [0u8; 4];
                for c in 0..4 {
                    row[c] = state[r + 4 * c];
                }
                for c in 0..4 {
                    state[r + 4 * ((c + r) % 4)] = row[c];
                }
            }
        };
        let inv_sub_bytes = |state: &mut [u8; 16]| {
            for b in state.iter_mut() {
                *b = inv_sbox[*b as usize];
            }
        };
        let inv_mix_columns = |state: &mut [u8; 16]| {
            for c in 0..4 {
                let col = [
                    state[4 * c],
                    state[4 * c + 1],
                    state[4 * c + 2],
                    state[4 * c + 3],
                ];
                state[4 * c] = gmul(col[0], 0x0e)
                    ^ gmul(col[1], 0x0b)
                    ^ gmul(col[2], 0x0d)
                    ^ gmul(col[3], 0x09);
                state[4 * c + 1] = gmul(col[0], 0x09)
                    ^ gmul(col[1], 0x0e)
                    ^ gmul(col[2], 0x0b)
                    ^ gmul(col[3], 0x0d);
                state[4 * c + 2] = gmul(col[0], 0x0d)
                    ^ gmul(col[1], 0x09)
                    ^ gmul(col[2], 0x0e)
                    ^ gmul(col[3], 0x0b);
                state[4 * c + 3] = gmul(col[0], 0x0b)
                    ^ gmul(col[1], 0x0d)
                    ^ gmul(col[2], 0x09)
                    ^ gmul(col[3], 0x0e);
            }
        };

        add_round_key(state, round_keys, nr);
        for round in (1..nr).rev() {
            inv_shift_rows(state);
            inv_sub_bytes(state);
            add_round_key(state, round_keys, round);
            inv_mix_columns(state);
        }
        inv_shift_rows(state);
        inv_sub_bytes(state);
        add_round_key(state, round_keys, 0);
    }

    /// FIPS-197 5.1's forward `Cipher` - needed only by the PDF `/V
    /// 5`/`/R` 6 "hardened hash" key derivation (ISO 32000-2
    /// Algorithm 2.B), which mixes its own running hash forward
    /// through real AES-128 *encryption*, not decryption. Every
    /// other cipher use in this reader only ever decrypts.
    fn cipher_block(state: &mut [u8; 16], round_keys: &[[u8; 4]]) {
        let nr = round_keys.len() / 4 - 1;
        let sub_bytes = |state: &mut [u8; 16]| {
            for b in state.iter_mut() {
                *b = SBOX[*b as usize];
            }
        };
        let shift_rows = |state: &mut [u8; 16]| {
            for r in 1..4 {
                let mut row = [0u8; 4];
                for c in 0..4 {
                    row[c] = state[r + 4 * c];
                }
                for c in 0..4 {
                    state[r + 4 * c] = row[(c + r) % 4];
                }
            }
        };
        let mix_columns = |state: &mut [u8; 16]| {
            for c in 0..4 {
                let col = [
                    state[4 * c],
                    state[4 * c + 1],
                    state[4 * c + 2],
                    state[4 * c + 3],
                ];
                state[4 * c] = gmul(col[0], 0x02) ^ gmul(col[1], 0x03) ^ col[2] ^ col[3];
                state[4 * c + 1] = col[0] ^ gmul(col[1], 0x02) ^ gmul(col[2], 0x03) ^ col[3];
                state[4 * c + 2] = col[0] ^ col[1] ^ gmul(col[2], 0x02) ^ gmul(col[3], 0x03);
                state[4 * c + 3] = gmul(col[0], 0x03) ^ col[1] ^ col[2] ^ gmul(col[3], 0x02);
            }
        };

        add_round_key(state, round_keys, 0);
        for round in 1..nr {
            sub_bytes(state);
            shift_rows(state);
            mix_columns(state);
            add_round_key(state, round_keys, round);
        }
        sub_bytes(state);
        shift_rows(state);
        add_round_key(state, round_keys, nr);
    }

    /// Forward AES-CBC encrypt with **no** padding - `data.len()`
    /// must already be a whole number of blocks, the caller's
    /// responsibility (the one place this is used, the hardened-hash
    /// mixing step below, always feeds it a multiple-of-64-bytes
    /// buffer by construction).
    fn aes_cbc_encrypt_no_padding(key: &[u8], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let round_keys = key_expansion(key);
        let mut prev = *iv;
        let mut out = Vec::with_capacity(data.len());
        for i in 0..data.len() / 16 {
            let block = &data[i * 16..i * 16 + 16];
            let mut state: [u8; 16] = block.try_into().expect("checked length");
            for j in 0..16 {
                state[j] ^= prev[j];
            }
            cipher_block(&mut state, &round_keys);
            out.extend_from_slice(&state);
            prev = state;
        }
        out
    }

    /// AES-CBC decrypt with **no** padding removed - used for the PDF
    /// `/V` 5 `/UE`/`/OE` fields, which are exactly 32 bytes (two
    /// blocks) of raw AES-256-CBC ciphertext under a zero IV with no
    /// PKCS#7 framing at all (unlike ordinary encrypted stream/string
    /// content, which always does carry PKCS#7 padding - see
    /// `aes_cbc_decrypt_pdf` below).
    pub(super) fn aes_cbc_decrypt_no_padding(key: &[u8], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let round_keys = key_expansion(key);
        let mut prev = *iv;
        let mut out = Vec::with_capacity(data.len());
        for i in 0..data.len() / 16 {
            let block = &data[i * 16..i * 16 + 16];
            let mut state: [u8; 16] = block.try_into().expect("checked length");
            let ciphertext = state;
            inv_cipher_block(&mut state, &round_keys);
            for j in 0..16 {
                state[j] ^= prev[j];
            }
            out.extend_from_slice(&state);
            prev = ciphertext;
        }
        out
    }

    /// ISO 32000-2 7.6.4.3.4 "Algorithm 2.B", the `/R` 6 "hardened
    /// hash" - a deliberately slow key-derivation function mixing
    /// `password`/`udata` (an owner-password check additionally
    /// folds in the already-decoded `/U` string; a user-password
    /// check passes an empty `udata`) forward through real AES-128
    /// *encryption* rounds, re-hashing the result with one of three
    /// different hash functions chosen by the encrypted output's own
    /// bytes each round, for at least 64 rounds and however many
    /// more it takes for the last output byte to drop to `round -
    /// 32` or below. `/R` 5 (Adobe's own pre-ISO-standardization
    /// draft revision, deprecated but still real and still produced
    /// by at least one real encoder found during this feature's own
    /// verification) uses a far simpler predecessor with no mixing
    /// loop at all - a single SHA-256 round over `password + salt +
    /// udata` - so `revision` selects between the two rather than
    /// this being two separate functions.
    pub(super) fn hardened_hash(
        password: &[u8],
        salt: &[u8],
        udata: &[u8],
        revision: i64,
    ) -> Vec<u8> {
        let mut k = sha256(&[password, salt, udata].concat()).to_vec();
        if revision < 6 {
            return k;
        }
        let mut round_no = 0u32;
        loop {
            let mut k1 = Vec::with_capacity(64 * (password.len() + k.len() + udata.len()));
            for _ in 0..64 {
                k1.extend_from_slice(password);
                k1.extend_from_slice(&k);
                k1.extend_from_slice(udata);
            }
            let iv: [u8; 16] = k[16..32].try_into().expect("k is always >= 32 bytes");
            let e = aes_cbc_encrypt_no_padding(&k[0..16], &iv, &k1);
            let selector: u32 = e[0..16].iter().map(|&b| u32::from(b)).sum::<u32>() % 3;
            k = match selector {
                0 => sha256(&e).to_vec(),
                1 => sha384(&e).to_vec(),
                _ => sha512(&e).to_vec(),
            };
            round_no += 1;
            if round_no >= 64 && u32::from(*e.last().expect("e is never empty")) <= round_no - 32 {
                break;
            }
        }
        k.truncate(32);
        k
    }

    /// AES-CBC decrypt with PKCS#7 unpadding, over a 16- or 32-byte
    /// key (AES-128 "AESV2" or AES-256 "AESV3" - the PDF Standard
    /// Security Handler's own two stream/string cipher choices) and
    /// a `data` blob shaped exactly as the spec's own convention for
    /// both lays it out: a 16-byte IV, then one or more 16-byte
    /// ciphertext blocks. Returns an error rather than panicking on
    /// any length that doesn't cleanly fit that shape or whose final
    /// padding byte doesn't validate - real, if rare, shapes a
    /// corrupted or wrongly-keyed decrypt can produce.
    pub(super) fn aes_cbc_decrypt_pdf(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < 16 || !(data.len() - 16).is_multiple_of(16) {
            bail!("AES-encrypted PDF stream/string isn't a whole number of 16-byte blocks");
        }
        let round_keys = key_expansion(key);
        let mut prev: [u8; 16] = data[0..16].try_into().expect("checked length");
        let mut out = Vec::with_capacity(data.len() - 16);
        let ciphertext_blocks = data[16..].len() / 16;
        for i in 0..ciphertext_blocks {
            let block = &data[16 + i * 16..16 + i * 16 + 16];
            let mut state: [u8; 16] = block.try_into().expect("checked length");
            let ciphertext = state;
            inv_cipher_block(&mut state, &round_keys);
            for i in 0..16 {
                state[i] ^= prev[i];
            }
            out.extend_from_slice(&state);
            prev = ciphertext;
        }
        // PKCS#7: the last byte names how many padding bytes were
        // appended (1-16) - every one of them must equal that same
        // value, or the key/data is wrong.
        let pad = *out.last().unwrap_or(&0) as usize;
        if pad == 0
            || pad > 16
            || pad > out.len()
            || !out[out.len() - pad..].iter().all(|&b| b as usize == pad)
        {
            bail!("AES-decrypted PDF data has invalid PKCS#7 padding");
        }
        out.truncate(out.len() - pad);
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn md5_matches_the_rfc_1321_test_suite() {
            assert_eq!(
                md5(b""),
                [
                    0xd4, 0x1d, 0x8c, 0xd9, 0x8f, 0x00, 0xb2, 0x04, 0xe9, 0x80, 0x09, 0x98, 0xec,
                    0xf8, 0x42, 0x7e
                ]
            );
            assert_eq!(
                md5(b"abc"),
                [
                    0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28,
                    0xe1, 0x7f, 0x72
                ]
            );
            assert_eq!(
                md5(b"The quick brown fox jumps over the lazy dog"),
                [
                    0x9e, 0x10, 0x7d, 0x9d, 0x37, 0x2b, 0xb6, 0x82, 0x6b, 0xd8, 0x1d, 0x35, 0x42,
                    0xa4, 0x19, 0xd6
                ]
            );
        }

        #[test]
        fn rc4_matches_a_standard_reference_vector() {
            // key="Key", plaintext="Plaintext" - a widely published
            // RC4 test vector, cross-checked directly against
            // PyCryptodome's own `ARC4` before being trusted.
            assert_eq!(
                rc4(b"Key", b"Plaintext"),
                [0xbb, 0xf3, 0x16, 0xe8, 0xd9, 0x40, 0xaf, 0x0a, 0xd3]
            );
        }

        #[test]
        fn inv_sbox_is_the_forward_sbox_permutation_inverse() {
            let inv = inv_sbox();
            for x in 0..=255u8 {
                assert_eq!(inv[SBOX[x as usize] as usize], x);
            }
        }

        #[test]
        fn aes128_decrypts_the_fips_197_appendix_b_vector() {
            // FIPS-197 Appendix B's own worked example, wrapped as a
            // one-block CBC "message" with a zero IV so the direct
            // ECB-equivalent ciphertext round-trips unchanged.
            let key: [u8; 16] = [
                0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
                0x0e, 0x0f,
            ];
            let plaintext: [u8; 16] = [
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff,
            ];
            let ciphertext: [u8; 16] = [
                0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
                0xc5, 0x5a,
            ];
            let round_keys = key_expansion(&key);
            let mut state = ciphertext;
            inv_cipher_block(&mut state, &round_keys);
            assert_eq!(state, plaintext);
            // The forward `Cipher` must be the exact inverse: re-
            // encrypting the recovered plaintext reproduces the same
            // ciphertext FIPS-197 Appendix B started from.
            let mut state2 = plaintext;
            cipher_block(&mut state2, &round_keys);
            assert_eq!(state2, ciphertext);
        }

        #[test]
        fn aes128_cbc_pdf_round_trips_and_rejects_bad_padding() {
            // Encrypted independently via PyCryptodome (AES-128-CBC,
            // a random IV, PKCS#7 padding) and decoded here to
            // confirm this decoder agrees with a real implementation
            // on real ciphertext, not just its own encoder.
            let key: [u8; 16] = *b"0123456789abcdef";
            // IV || one padded block of "Hello, PDF!" (11 bytes + 5
            // bytes of 0x05 padding), generated with PyCryptodome
            // using this exact key and a fixed IV for reproducibility.
            let data: [u8; 32] = [
                0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
                0x0e, 0x0f, 0x5e, 0xf0, 0x7e, 0x8f, 0x4a, 0x7b, 0x81, 0x8d, 0x33, 0x6f, 0xfb, 0x60,
                0x11, 0xe6, 0x36, 0xa5,
            ];
            assert_eq!(aes_cbc_decrypt_pdf(&key, &data).unwrap(), b"Hello, PDF!");
            let mut corrupted = data;
            let last = corrupted.len() - 1;
            corrupted[last] ^= 0xFF;
            assert!(aes_cbc_decrypt_pdf(&key, &corrupted).is_err());
        }

        #[test]
        fn sha256_matches_known_vectors() {
            assert_eq!(
                sha256(b""),
                [
                    0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99,
                    0x6f, 0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95,
                    0x99, 0x1b, 0x78, 0x52, 0xb8, 0x55
                ]
            );
            assert_eq!(
                sha256(b"abc"),
                [
                    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d,
                    0xae, 0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10,
                    0xff, 0x61, 0xf2, 0x00, 0x15, 0xad
                ]
            );
        }

        #[test]
        fn sha512_and_sha384_match_known_vectors() {
            let sha512_empty = sha512(b"");
            assert_eq!(
                sha512_empty[..8],
                [0xcf, 0x83, 0xe1, 0x35, 0x7e, 0xef, 0xb8, 0xbd]
            );
            assert_eq!(
                sha512_empty[56..],
                [0xa5, 0x38, 0x32, 0x7a, 0xf9, 0x27, 0xda, 0x3e]
            );
            let sha512_abc = sha512(b"abc");
            assert_eq!(
                sha512_abc[..8],
                [0xdd, 0xaf, 0x35, 0xa1, 0x93, 0x61, 0x7a, 0xba]
            );

            let sha384_empty = sha384(b"");
            assert_eq!(
                sha384_empty[..8],
                [0x38, 0xb0, 0x60, 0xa7, 0x51, 0xac, 0x96, 0x38]
            );
            let sha384_abc = sha384(b"abc");
            assert_eq!(
                sha384_abc[..8],
                [0xcb, 0x00, 0x75, 0x3f, 0x45, 0xa3, 0x5e, 0x8b]
            );
        }

        #[test]
        fn cipher_and_inv_cipher_round_trip_aes256() {
            // A larger, 32-byte key exercises the generalized
            // key_expansion's own Nk=8 branch (the extra mid-schedule
            // SubWord FIPS-197 5.2 calls out for keys wider than
            // AES-128/192) - round-tripped through both cipher
            // directions rather than checked against an external
            // fixed vector, which is still a real, meaningful check
            // since `inv_cipher_block` was already independently
            // verified against FIPS-197's own AES-128 vector above.
            let key: [u8; 32] = *b"01234567890123456789012345678901";
            let plaintext: [u8; 16] = *b"Sixteen bytes ok";
            let round_keys = key_expansion(&key);
            let mut state = plaintext;
            cipher_block(&mut state, &round_keys);
            assert_ne!(state, plaintext);
            inv_cipher_block(&mut state, &round_keys);
            assert_eq!(state, plaintext);
        }
    }
}

/// A PDF object value. `Str` holds raw bytes (font decoding is a
/// separate, later step - these bytes are whatever the content stream
/// literally contained, escapes already processed). `Name` holds raw
/// bytes too (`#XX` escapes decoded), compared as bytes throughout -
/// dictionary keys are never decoded to text for lookup. `Ref` is
/// always an indirect reference, resolved lazily through the xref
/// table by `resolve`.
#[derive(Clone, Debug, PartialEq)]
enum PdfObj {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Name(Vec<u8>),
    Str(Vec<u8>),
    Array(Vec<PdfObj>),
    Dict(BTreeMap<Vec<u8>, PdfObj>),
    Ref(u32, u32),
    Stream {
        dict: BTreeMap<Vec<u8>, PdfObj>,
        data: Vec<u8>,
    },
}

impl PdfObj {
    fn as_int(&self) -> Option<i64> {
        match self {
            PdfObj::Int(n) => Some(*n),
            _ => None,
        }
    }

    fn as_name(&self) -> Option<&[u8]> {
        match self {
            PdfObj::Name(n) => Some(n),
            _ => None,
        }
    }

    /// Any number, integer or real - PDF treats the two
    /// interchangeably wherever a number is expected.
    fn as_num(&self) -> Option<f64> {
        match self {
            PdfObj::Int(n) => Some(*n as f64),
            PdfObj::Float(f) => Some(*f),
            _ => None,
        }
    }
}

/// Byte cursor over a slice, with save/restore positions (plain
/// `usize` copies) so speculative parses - `12 0 R` detection, stream
/// keyword checks - backtrack for free. Serves both the object parser
/// below and xref/trailer scanning, but never content-stream operator
/// interpretation, which walks spans with its own lightweight cursor
/// for a different reason (operator arity, not value grammar).
struct PdfLexer<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PdfLexer<'a> {
    fn new(data: &'a [u8]) -> Self {
        PdfLexer { data, pos: 0 }
    }

    fn exhausted(&self) -> bool {
        self.pos >= self.data.len()
    }

    /// Whitespace (NUL TAB LF FF CR space) plus `%`-to-end-of-line
    /// comments. A comment runs through the line break itself, so a
    /// `%` at the very start of a stream's data region could in
    /// principle eat real bytes - in practice this lexer only ever
    /// runs over structural regions (xref, trailer, object headers,
    /// dictionaries), never raw stream payloads, which are sliced by
    /// known length instead.
    fn skip_ws(&mut self) {
        while self.pos < self.data.len() {
            match self.data[self.pos] {
                0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20 => self.pos += 1,
                b'%' => {
                    while self.pos < self.data.len()
                        && !matches!(self.data[self.pos], b'\r' | b'\n')
                    {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.data.get(self.pos).copied()
    }

    fn expect(&mut self, token: &[u8]) -> Result<()> {
        self.skip_ws();
        if self.data[self.pos..].starts_with(token) {
            self.pos += token.len();
            Ok(())
        } else {
            bail!("expected {token:?} while parsing a PDF value");
        }
    }

    fn parse_int_at(&mut self) -> Result<i64> {
        self.skip_ws();
        let start = self.pos;
        if self.data.get(self.pos) == Some(&b'+') || self.data.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let digits = self.pos;
        while self.data.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        if digits == self.pos {
            bail!("expected an integer while parsing a PDF value");
        }
        std::str::from_utf8(&self.data[start..self.pos])
            .map_err(|_| anyhow!("non-UTF8 digits while parsing a PDF integer"))?
            .parse::<i64>()
            .map_err(|_| anyhow!("integer out of range while parsing a PDF value"))
    }

    fn parse_number_or_ref(&mut self) -> Result<PdfObj> {
        let start = self.pos;
        // A number carries an optional fraction/exponent tail; an
        // integer is additionally the possible head of an indirect
        // reference (`12 0 R`), resolved by peeking (not committing)
        // at what follows. `start` rewinds either way, so no branch
        // below can leave the cursor mid-token on failure.
        let mut end = start;
        if self.data.get(end) == Some(&b'+') || self.data.get(end) == Some(&b'-') {
            end += 1;
        }
        while self.data.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        let mut is_float = false;
        let mut tail = end;
        if self.data.get(tail) == Some(&b'.') {
            is_float = true;
            tail += 1;
            while self.data.get(tail).is_some_and(u8::is_ascii_digit) {
                tail += 1;
            }
        }
        if matches!(self.data.get(tail), Some(b'e') | Some(b'E')) {
            is_float = true;
            tail += 1;
            if self.data.get(tail) == Some(&b'+') || self.data.get(tail) == Some(&b'-') {
                tail += 1;
            }
            while self.data.get(tail).is_some_and(u8::is_ascii_digit) {
                tail += 1;
            }
        }
        if tail == start || (tail == start + 1 && !self.data[start].is_ascii_digit()) {
            bail!("expected a number while parsing a PDF value");
        }
        if !is_float {
            // Possible `num gen R`: only an integer head with exactly
            // two integer components followed by a bare `R` qualifies.
            // `R` must end at a token boundary - end of input,
            // whitespace, or a delimiter - so `12 0 Root` never
            // misreads as a reference plus a stray suffix, while the
            // overwhelmingly common `3 0 R 4 0 R` (reference followed
            // by another object) still resolves. An earlier draft
            // skipped whitespace *after* `R` and then demanded a
            // delimiter, which accepted only `R]`/`R>>`/EOF and
            // rejected every real reference followed by another token
            // - caught by the first real file, whose every Kids entry
            // failed, not by any unit test (all of which ended at
            // input end).
            // The generation digits are sliced out of the probe's own
            // already-validated span, never recomputed from the outer
            // offsets (an earlier draft did the latter and sliced a
            // space instead of the digits - caught by the `12 0 R`
            // unit test, not by inspection).
            let mut probe = PdfLexer::new(&self.data[end..]);
            probe.skip_ws();
            let gen_start = probe.pos;
            while probe.data.get(probe.pos).is_some_and(u8::is_ascii_digit) {
                probe.pos += 1;
            }
            // Whitespace between the generation number and `R` is
            // legal (`12 0 R`) - without this skip the probe only
            // ever matched the never-written `12 0R` shape, and both
            // the `12 0 R` unit test and the xref-trailer parse
            // failed on the identical missing step. `gen_end` is
            // captured before the skip: the generation slice must
            // cover digits only, never the trailing space (an
            // earlier revision of this very fix sliced `..probe.pos`
            // after skipping and `"0 ".parse::<u32>()` failed on
            // every real reference - caught by the same two tests,
            // not by inspection).
            let gen_end = probe.pos;
            probe.skip_ws();
            if gen_end > gen_start
                && probe.data[probe.pos..].starts_with(b"R")
                && probe
                    .data
                    .get(probe.pos + 1)
                    .is_none_or(|b| b.is_ascii_whitespace() || is_pdf_delimiter(*b))
            {
                let num: u32 = std::str::from_utf8(&self.data[start..end])
                    .map_err(|_| anyhow!("non-UTF8 digits in a PDF reference"))?
                    .parse()
                    .map_err(|_| anyhow!("reference number out of range"))?;
                let gen_num: u32 = std::str::from_utf8(&probe.data[gen_start..gen_end])
                    .map_err(|_| anyhow!("non-UTF8 digits in a PDF reference"))?
                    .parse()
                    .map_err(|_| anyhow!("reference generation out of range"))?;
                // Past `R` itself; any following whitespace belongs to
                // the normal inter-token skipping, not this reference.
                self.pos = end + probe.pos + 1;
                return Ok(PdfObj::Ref(num, gen_num));
            }
            self.pos = end;
            let value: i64 = std::str::from_utf8(&self.data[start..end])
                .map_err(|_| anyhow!("non-UTF8 digits while parsing a PDF integer"))?
                .parse()
                .map_err(|_| anyhow!("integer out of range while parsing a PDF value"))?;
            return Ok(PdfObj::Int(value));
        }
        self.pos = tail;
        let value: f64 = std::str::from_utf8(&self.data[start..tail])
            .map_err(|_| anyhow!("non-UTF8 digits while parsing a PDF number"))?
            .parse()
            .map_err(|_| anyhow!("malformed number while parsing a PDF value"))?;
        Ok(PdfObj::Float(value))
    }

    fn parse_name(&mut self) -> Result<PdfObj> {
        // Caller has consumed the leading `/`.
        let mut out = Vec::new();
        while let Some(&b) = self.data.get(self.pos) {
            if is_pdf_delimiter(b) || b.is_ascii_whitespace() {
                break;
            }
            if b == b'#' {
                let hex = self
                    .data
                    .get(self.pos + 1..self.pos + 3)
                    .ok_or_else(|| anyhow!("truncated `#` escape in a PDF name"))?;
                let digits = std::str::from_utf8(hex)
                    .map_err(|_| anyhow!("non-UTF8 `#` escape in a PDF name"))?;
                let byte = u8::from_str_radix(digits, 16)
                    .map_err(|_| anyhow!("malformed `#` escape in a PDF name"))?;
                out.push(byte);
                self.pos += 3;
            } else {
                out.push(b);
                self.pos += 1;
            }
        }
        if out.is_empty() {
            bail!("empty name while parsing a PDF value");
        }
        Ok(PdfObj::Name(out))
    }

    fn parse_literal_string(&mut self) -> Result<PdfObj> {
        // Caller has consumed the opening `(`. Nesting counts, every
        // backslash escape resolves to its real byte (`\ddd` octal up
        // to 3 digits, `\<newline>` line continuation contributing
        // nothing), and an unbalanced end is a clean error, never a
        // silent truncation.
        let mut out = Vec::new();
        let mut depth = 1usize;
        while depth > 0 {
            let Some(&b) = self.data.get(self.pos) else {
                bail!("unterminated string while parsing a PDF value");
            };
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b);
                }
                b')' => {
                    depth -= 1;
                    if depth > 0 {
                        out.push(b);
                    }
                }
                b'\\' => {
                    let Some(&e) = self.data.get(self.pos) else {
                        bail!("unterminated escape while parsing a PDF value");
                    };
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.data.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        d if d.is_ascii_digit() => {
                            let mut value = (d - b'0') as u32;
                            for _ in 0..2 {
                                if let Some(&o) = self.data.get(self.pos) {
                                    if !(b'0'..=b'7').contains(&o) {
                                        break;
                                    }
                                    value = value * 8 + u32::from(o - b'0');
                                    self.pos += 1;
                                }
                            }
                            // Octal escapes wrap at a byte by
                            // construction (`\777` is 511 = 0x1FF) -
                            // PDF readers take the low byte.
                            out.push((value & 0xFF) as u8);
                        }
                        _ => out.push(e),
                    }
                }
                _ => out.push(b),
            }
        }
        Ok(PdfObj::Str(out))
    }

    fn parse_hex_string(&mut self) -> Result<PdfObj> {
        // Caller has consumed the opening `<` (and it isn't `<<`).
        // Whitespace inside is ignored; an odd trailing nibble pads
        // with a zero low half, per the spec.
        let mut out = Vec::new();
        let mut high: Option<u8> = None;
        loop {
            let Some(&b) = self.data.get(self.pos) else {
                bail!("unterminated hex string while parsing a PDF value");
            };
            self.pos += 1;
            if b == b'>' {
                break;
            }
            if b.is_ascii_whitespace() {
                continue;
            }
            let digit = (b as char)
                .to_digit(16)
                .ok_or_else(|| anyhow!("non-hex digit inside a PDF hex string"))?
                as u8;
            match high.take() {
                None => high = Some(digit),
                Some(h) => out.push(h << 4 | digit),
            }
        }
        if let Some(h) = high {
            out.push(h << 4);
        }
        Ok(PdfObj::Str(out))
    }

    fn parse_array(&mut self, depth: usize) -> Result<PdfObj> {
        if depth >= MAX_PDF_DEPTH {
            bail!("PDF value nested too deep - refusing rather than recursing without bound");
        }
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None => bail!("unterminated array while parsing a PDF value"),
                Some(b']') => {
                    self.pos += 1;
                    return Ok(PdfObj::Array(items));
                }
                _ => items.push(self.parse_object(depth + 1)?),
            }
        }
    }

    fn parse_dict(&mut self, depth: usize) -> Result<PdfObj> {
        if depth >= MAX_PDF_DEPTH {
            bail!("PDF value nested too deep - refusing rather than recursing without bound");
        }
        let mut map = BTreeMap::new();
        loop {
            match self.peek() {
                None => bail!("unterminated dictionary while parsing a PDF value"),
                Some(b'/') => {
                    self.pos += 1;
                    let PdfObj::Name(key) = self.parse_name()? else {
                        unreachable!("parse_name always returns a Name");
                    };
                    let value = self.parse_object(depth + 1)?;
                    map.insert(key, value);
                }
                _ => {
                    self.expect(b">>")?;
                    return Ok(PdfObj::Dict(map));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<PdfObj> {
        if depth >= MAX_PDF_DEPTH {
            bail!("PDF value nested too deep - refusing rather than recursing without bound");
        }
        match self.peek() {
            None => bail!("unexpected end of input while parsing a PDF value"),
            Some(b'[') => {
                self.pos += 1;
                self.parse_array(depth)
            }
            Some(b'<') => {
                // `<<` opens a dictionary, `<` a hex string - one byte
                // of lookahead, no backtracking needed either way.
                if self.data.get(self.pos + 1) == Some(&b'<') {
                    self.pos += 2;
                    self.parse_dict(depth)
                } else {
                    self.pos += 1;
                    self.parse_hex_string()
                }
            }
            Some(b'(') => {
                self.pos += 1;
                self.parse_literal_string()
            }
            Some(b'/') => {
                self.pos += 1;
                self.parse_name()
            }
            Some(b) if b.is_ascii_digit() || b == b'+' || b == b'-' || b == b'.' => {
                self.parse_number_or_ref()
            }
            Some(b) if b.is_ascii_alphabetic() => {
                let start = self.pos;
                while self
                    .data
                    .get(self.pos)
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    self.pos += 1;
                }
                match &self.data[start..self.pos] {
                    b"true" => Ok(PdfObj::Bool(true)),
                    b"false" => Ok(PdfObj::Bool(false)),
                    b"null" => Ok(PdfObj::Null),
                    other => bail!(
                        "unexpected keyword while parsing a PDF value: {}",
                        String::from_utf8_lossy(other)
                    ),
                }
            }
            Some(b) => bail!("unexpected byte {b:#04x} while parsing a PDF value"),
        }
    }
}

/// PDF delimiter bytes: every token boundary in the format's grammar.
/// `{`/`}` are reserved, never legal in a real file - treated as
/// delimiters here anyway so they fail at lookup time with a clean
/// message rather than gluing two tokens into one.
fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[cfg(test)]
mod lexer_tests {
    use super::*;

    fn parse(s: &[u8]) -> PdfObj {
        PdfLexer::new(s)
            .parse_object(0)
            .expect("test input must parse")
    }

    #[test]
    fn primitives_and_keywords() {
        assert_eq!(parse(b"42"), PdfObj::Int(42));
        assert_eq!(parse(b"-7"), PdfObj::Int(-7));
        assert_eq!(parse(b"3.125"), PdfObj::Float(3.125));
        assert_eq!(parse(b"true"), PdfObj::Bool(true));
        assert_eq!(parse(b"false"), PdfObj::Bool(false));
        assert_eq!(parse(b"null"), PdfObj::Null);
        assert_eq!(parse(b"12 0 R"), PdfObj::Ref(12, 0));
        // A reference followed by another token (the overwhelmingly
        // common real shape - `/Kids [3 0 R 4 0 R]`) must resolve too,
        // not just one at end of input: an earlier draft demanded a
        // delimiter after `R` and rejected all of these, caught by the
        // first real file rather than any test that ended at EOF.
        assert_eq!(
            parse(b"[3 0 R 4 0 R]"),
            PdfObj::Array(vec![PdfObj::Ref(3, 0), PdfObj::Ref(4, 0)])
        );
        // A trailing `R` without two integers ahead is not a reference.
        assert!(PdfLexer::new(b"R").parse_object(0).is_err());
    }

    #[test]
    fn names_decode_hash_escapes() {
        assert_eq!(parse(b"/Type"), PdfObj::Name(b"Type".to_vec()));
        assert_eq!(parse(b"/A#20B"), PdfObj::Name(b"A B".to_vec()));
        assert!(PdfLexer::new(b"/").parse_object(0).is_err());
    }

    #[test]
    fn literal_strings_handle_nesting_and_escapes() {
        assert_eq!(parse(b"(a(b)c)"), PdfObj::Str(b"a(b)c".to_vec()));
        // `\n` newline, `\)` escaped paren, `\101` octal `A`. The
        // nested `(b...` pair's own closer is data (pushed), only the
        // final `)` terminates - so the content ends `...cA)`, not
        // `...cA`. An earlier draft of this very expectation forgot
        // that closer and blamed the parser; a step-trace of the
        // depth counter proved the parser right and the expectation
        // wrong, which is exactly why this comment exists.
        assert_eq!(
            parse(b"(a\n(b\\)c\\101))"),
            PdfObj::Str(b"a\n(b)cA)".to_vec())
        );
        // `\<newline>` contributes nothing (line continuation).
        assert_eq!(parse(b"(a\\\n b)"), PdfObj::Str(b"a b".to_vec()));
        assert!(PdfLexer::new(b"(abc").parse_object(0).is_err());
    }

    #[test]
    fn hex_strings_ignore_whitespace_and_pad_odd_nibbles() {
        assert_eq!(parse(b"<4142>"), PdfObj::Str(b"AB".to_vec()));
        assert_eq!(parse(b"<41 42>"), PdfObj::Str(b"AB".to_vec()));
        assert_eq!(parse(b"<4>"), PdfObj::Str(b"@".to_vec()));
        assert!(PdfLexer::new(b"<41").parse_object(0).is_err());
        assert!(PdfLexer::new(b"<zz>").parse_object(0).is_err());
    }

    #[test]
    fn arrays_and_dicts_nest() {
        assert_eq!(
            parse(b"[1 /A (x)]"),
            PdfObj::Array(vec![
                PdfObj::Int(1),
                PdfObj::Name(b"A".to_vec()),
                PdfObj::Str(b"x".to_vec()),
            ])
        );
        let mut map = BTreeMap::new();
        map.insert(b"Type".to_vec(), PdfObj::Name(b"Page".to_vec()));
        map.insert(b"Count".to_vec(), PdfObj::Int(3));
        // Keys compare as raw bytes either way.
        assert_eq!(parse(b"<< /Type /Page /Count 3 >>"), PdfObj::Dict(map));
        assert!(PdfLexer::new(b"[1 2").parse_object(0).is_err());
    }

    #[test]
    fn comments_and_whitespace_are_ignored() {
        assert_eq!(parse(b"% comment\n42"), PdfObj::Int(42));
    }
}

/// Every string in `obj` decrypted under indirect object `num`'s key -
/// a string in an encrypted file is encrypted with the key of the
/// indirect object that contains it (ISO 32000-1 7.6.2), direct
/// sub-objects included. A string that fails to decrypt stays as is.
fn decrypt_strings(enc: &PdfEncryption, num: u32, gen_num: u16, obj: PdfObj) -> PdfObj {
    match obj {
        PdfObj::Str(bytes) => PdfObj::Str(enc.decrypt(num, gen_num, &bytes).unwrap_or(bytes)),
        PdfObj::Array(items) => PdfObj::Array(
            items
                .into_iter()
                .map(|o| decrypt_strings(enc, num, gen_num, o))
                .collect(),
        ),
        PdfObj::Dict(map) => PdfObj::Dict(
            map.into_iter()
                .map(|(k, v)| (k, decrypt_strings(enc, num, gen_num, v)))
                .collect(),
        ),
        other => other,
    }
}

/// A form field's `/V` as a JSON value: text as a string (a PDF text
/// string, 7.9.2.2), a checkbox/radio state name as its name (`Off`
/// when unchecked), a multi-select choice as an array. A rich-text
/// stream or signature dictionary has no plain value.
fn form_value_to_json(v: &PdfObj) -> JsonValue {
    match v {
        PdfObj::Str(b) => JsonValue::String(decode_text_string(b)),
        PdfObj::Name(n) => JsonValue::String(String::from_utf8_lossy(n).into_owned()),
        PdfObj::Int(i) => JsonValue::from(*i),
        PdfObj::Float(f) => JsonValue::from(*f),
        PdfObj::Bool(b) => JsonValue::Bool(*b),
        PdfObj::Array(items) => JsonValue::Array(items.iter().map(form_value_to_json).collect()),
        _ => JsonValue::Null,
    }
}

/// More fields than any real form has; bounds a hostile field tree.
const MAX_FORM_FIELDS: usize = 100_000;

impl PdfReader {
    /// `obj` resolved, with its strings decrypted when it's an
    /// indirect object stored directly in an encrypted file (objects
    /// inside an object stream are covered by the stream's own
    /// decryption). A direct object has no number to derive a key
    /// from, so in an encrypted file its strings can't be trusted -
    /// `None` then.
    fn resolve_plain(&mut self, obj: &PdfObj, path: &Path) -> Result<Option<PdfObj>> {
        let resolved = self.resolve(obj, 0, path)?;
        let Some(enc) = &self.encryption else {
            return Ok(Some(resolved));
        };
        match obj {
            PdfObj::Ref(num, gen_num) => match self.xref.get(num) {
                Some(XrefEntry::Offset(_)) => {
                    Ok(Some(decrypt_strings(enc, *num, *gen_num as u16, resolved)))
                }
                _ => Ok(Some(resolved)),
            },
            _ => Ok(None),
        }
    }

    /// The interactive form's terminal fields (ISO 32000-1 12.7), as
    /// `(fully qualified name, value)` in document order. A field's
    /// full name joins its ancestors' partial names (`/T`) with `.`;
    /// a kid with no `/T` is one of the field's widgets, not a field.
    /// `/V` inherits down the tree. A field with no value is `null`,
    /// so it still shows up as a column. No `/AcroForm` means none.
    fn form_fields(&mut self, path: &Path) -> Result<Vec<(String, JsonValue)>> {
        let root_ref = self
            .trailer
            .get(b"Root".as_slice())
            .cloned()
            .unwrap_or(PdfObj::Null);
        let Ok(PdfObj::Dict(root)) = self.resolve(&root_ref, 0, path) else {
            return Ok(Vec::new());
        };
        let Some(form_ref) = root.get(b"AcroForm".as_slice()) else {
            return Ok(Vec::new());
        };
        let Ok(PdfObj::Dict(form)) = self.resolve(form_ref, 0, path) else {
            return Ok(Vec::new());
        };
        let fields_ref = form
            .get(b"Fields".as_slice())
            .cloned()
            .unwrap_or(PdfObj::Null);
        let Ok(PdfObj::Array(fields)) = self.resolve(&fields_ref, 0, path) else {
            return Ok(Vec::new());
        };
        let mut out: Vec<(String, JsonValue)> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut visited: HashSet<u32> = HashSet::new();
        let mut stack: Vec<(PdfObj, String, Option<PdfObj>, usize)> = fields
            .into_iter()
            .rev()
            .map(|f| (f, String::new(), None, 0))
            .collect();
        while let Some((field_ref, parent, inherited, depth)) = stack.pop() {
            if depth > MAX_PDF_DEPTH || out.len() >= MAX_FORM_FIELDS {
                break;
            }
            if let PdfObj::Ref(num, _) = field_ref
                && !visited.insert(num)
            {
                continue;
            }
            let Some(PdfObj::Dict(field)) = self.resolve_plain(&field_ref, path).ok().flatten()
            else {
                continue;
            };
            let name = match field.get(b"T".as_slice()) {
                Some(PdfObj::Str(t)) => {
                    let t = decode_text_string(t);
                    if parent.is_empty() {
                        t
                    } else {
                        format!("{parent}.{t}")
                    }
                }
                _ => parent.clone(),
            };
            let value = field.get(b"V".as_slice()).cloned().or(inherited);
            let kids = match field.get(b"Kids".as_slice()) {
                Some(k) => match self.resolve(k, 0, path) {
                    Ok(PdfObj::Array(k)) => k,
                    _ => Vec::new(),
                },
                None => Vec::new(),
            };
            let mut field_kids = Vec::new();
            for kid in kids {
                if let Some(PdfObj::Dict(d)) = self.resolve_plain(&kid, path).ok().flatten()
                    && d.contains_key(b"T".as_slice())
                {
                    field_kids.push(kid);
                }
            }
            if field_kids.is_empty() {
                if !name.is_empty() && seen_names.insert(name.clone()) {
                    let v = value.as_ref().map_or(JsonValue::Null, form_value_to_json);
                    out.push((name, v));
                }
            } else {
                for kid in field_kids.into_iter().rev() {
                    stack.push((kid, name.clone(), value.clone(), depth + 1));
                }
            }
        }
        Ok(out)
    }

    /// A page's annotation text: the `/Contents` of every annotation
    /// except form widgets, links, and pop-ups (which only repeat
    /// their parent's text) - comments, notes, highlights' remarks,
    /// free-text boxes. Best-effort like `form_fields`: an annotation
    /// that won't resolve is skipped.
    fn page_annotations(
        &mut self,
        page: &BTreeMap<Vec<u8>, PdfObj>,
        path: &Path,
    ) -> Result<Vec<String>> {
        let Some(annots_ref) = page.get(b"Annots".as_slice()) else {
            return Ok(Vec::new());
        };
        let Ok(PdfObj::Array(annots)) = self.resolve(annots_ref, 0, path) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for annot in annots {
            let Some(PdfObj::Dict(d)) = self.resolve_plain(&annot, path).ok().flatten() else {
                continue;
            };
            let subtype = d.get(b"Subtype".as_slice()).and_then(PdfObj::as_name);
            if matches!(subtype, Some(b"Widget") | Some(b"Link") | Some(b"Popup")) {
                continue;
            }
            if let Some(PdfObj::Str(c)) = d.get(b"Contents".as_slice()) {
                let text = decode_text_string(c);
                let text = text.trim();
                if !text.is_empty() {
                    out.push(text.to_string());
                }
            }
        }
        Ok(out)
    }
}

/// A PDF's document-information strings (`author`, `title`, ...).
pub(crate) fn pdf_document_info(path: &Path) -> Result<Vec<(String, String)>> {
    Ok(PdfReader::open(path)?.document_info(path))
}

/// A PDF's interactive-form field values as one record, one column
/// per fully qualified field name - the way a filled-in form is one
/// row of data. `None` when the file has no form fields.
pub(crate) fn pdf_form_profiles(
    path: &Path,
    n_samples: usize,
) -> Result<Option<Vec<ColumnProfile>>> {
    let mut reader = PdfReader::open(path)?;
    let fields = reader.form_fields(path)?;
    if fields.is_empty() {
        return Ok(None);
    }
    let mut record = json_support::Map::with_capacity(fields.len());
    for (name, value) in fields {
        record.push_unique(name, value);
    }
    Ok(Some(profile_json_records(&[record], n_samples)))
}

/// The PDF row-source for `--sql-mode inline`. The pages table is
/// one record per page (`page_number`, `text`, and `annotations`
/// when profiled), decoded exactly as `columns_from_pdf` does; the
/// `<file>_form` table (`form == true`) is the form's one record.
pub(crate) fn stream_pdf_rows_for_sql(
    path: &Path,
    form: bool,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut reader = PdfReader::open(path)?;
    if form {
        // A full field name's `.`s are the form's own hierarchy (a
        // partial name can't contain one, ISO 32000-1 12.7.3.2), and
        // the SQL extractor walks a column name's `.`s as nesting - so
        // the record is nested to match.
        let mut record = json_support::Map::new();
        for (name, value) in reader.form_fields(path)? {
            let mut parts: Vec<&str> = name.split('.').collect();
            let leaf = parts.pop().unwrap_or_default().to_string();
            let mut map = &mut record;
            for part in parts {
                if !matches!(map.get(part), Some(JsonValue::Object(_))) {
                    map.insert(
                        part.to_string(),
                        JsonValue::Object(json_support::Map::new()),
                    );
                }
                let Some(JsonValue::Object(child)) = map.get_mut(part) else {
                    unreachable!("just inserted an object");
                };
                map = child;
            }
            map.insert(leaf, value);
        }
        return json_emit_row_for_sql(&JsonValue::Object(record), columns, records_mode, sink);
    }
    let pages = reader.page_list(path)?;
    let mut font_cache: HashMap<(FontScope, Vec<u8>), PdfFont> = HashMap::new();
    for (idx, (page, resources)) in pages.iter().enumerate() {
        if sink.done {
            break;
        }
        let text = reader.page_text(page, resources, idx, &mut font_cache, path)?;
        let annotations = reader.page_annotations(page, path)?;
        let mut record = json_support::Map::new();
        record.push_unique("page_number".to_string(), JsonValue::from(idx as u64 + 1));
        record.push_unique(
            "text".to_string(),
            if text.is_empty() {
                JsonValue::Null
            } else {
                JsonValue::String(text)
            },
        );
        record.push_unique(
            "annotations".to_string(),
            if annotations.is_empty() {
                JsonValue::Null
            } else {
                JsonValue::Array(annotations.into_iter().map(JsonValue::String).collect())
            },
        );
        json_emit_row_for_sql(&JsonValue::Object(record), columns, records_mode, sink)?;
    }
    Ok(())
}

/// Profiles a PDF as one record per page (`page_number`, `text`) -
/// the natural record shape the way MBOX is one record per message:
/// a whole document as one row would lose all per-page signal, and
/// pages are the finest structural unit with independent content.
/// `--nrows` bounds pages decoded (streams decode on demand per page,
/// so an early stop never touches later pages' bytes at all). A PDF
/// with no pages yields no columns, the same empty-table shape every
/// other reader already produces for schema-less input.
pub(crate) fn columns_from_pdf(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let mut reader = PdfReader::open(path)?;
    let pages = reader.page_list(path)?;
    let mut num_acc = ColumnAccumulatorState::new();
    let mut text_acc = ColumnAccumulatorState::new();
    let mut font_cache: HashMap<(FontScope, Vec<u8>), PdfFont> = HashMap::new();
    let mut annot_acc = JsonPathAccumulator::new(n_samples);
    let mut any_annotations = false;
    let mut kept = 0usize;
    for (idx, (page, resources)) in pages.iter().enumerate() {
        if nrows.is_some_and(|limit| kept >= limit) {
            break;
        }
        num_acc.push((idx + 1).to_string(), n_samples);
        let text = reader.page_text(page, resources, idx, &mut font_cache, path)?;
        if !text.is_empty() {
            text_acc.push(text, n_samples);
        }
        let annotations = reader.page_annotations(page, path)?;
        if !annotations.is_empty() {
            any_annotations = true;
            annot_acc.push(&JsonValue::Array(
                annotations.into_iter().map(JsonValue::String).collect(),
            ));
        }
        kept += 1;
    }
    if kept == 0 {
        return Ok(Vec::new());
    }
    let mut text = text_acc.into_profile("text".to_string(), kept);
    let stats = &reader.text_stats;
    let mut disclosed = Vec::new();
    if !stats.undecodable_fonts.is_empty() {
        disclosed.push(format!(
            "{} font(s) couldn't be decoded at all, so their text reads as U+FFFD ({}: {})",
            stats.undecodable_fonts.len(),
            if stats.undecodable_fonts.len() == 1 {
                "reason"
            } else {
                "first"
            },
            stats.first_font_failure.as_deref().unwrap_or("unknown")
        ));
    }
    if stats.unmapped_codes > 0 {
        let why = match &stats.first_code_gap {
            Some(reason) => format!(" (first known reason: {reason})"),
            None => String::new(),
        };
        disclosed.push(format!(
            "{} character code(s) had no Unicode mapping in their font and read as U+FFFD{why}",
            stats.unmapped_codes
        ));
    }
    if stats.skipped_forms > 0 {
        disclosed.push(format!(
            "text of {} Form XObject(s) skipped because it couldn't be decoded ({}: {})",
            stats.skipped_forms,
            if stats.skipped_forms == 1 {
                "reason"
            } else {
                "first"
            },
            stats.first_skip_reason.as_deref().unwrap_or("unknown")
        ));
    }
    if !disclosed.is_empty() {
        if !text.notes.is_empty() {
            text.notes.push_str("; ");
        }
        text.notes.push_str(&disclosed.join("; "));
    }
    let mut out = vec![num_acc.into_profile("page_number".to_string(), kept), text];
    // Only a document that has annotation text gets the column, so
    // every other PDF's output is unchanged.
    if any_annotations {
        out.extend(annot_acc.finish("annotations".to_string(), kept));
    }
    Ok(out)
}

/// One cross-reference entry: where object `n` lives. `Free` covers
/// both genuinely free slots and numbers the table never mentions at
/// all (both resolve to null, per the spec's own dangling-reference
/// rule) - no separate "unknown" state is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum XrefEntry {
    Free,
    Offset(u64),
    Compressed { objstm: u32, index: usize },
}

/// The Standard Security Handler's own padding string (ISO 32000-1
    /// 7.6.3.3, "Algorithm 2") - XORed/appended to a user password before
    /// hashing, always used bare here since this reader only ever
    /// attempts an empty password (see `PdfReader::setup_encryption`'s
    /// own doc comment for why that's the right assumption).
    #[rustfmt::skip]
    const PDF_PASSWORD_PAD: [u8; 32] = [
        0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41,
        0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
        0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80,
        0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
    ];

/// ISO 32000-1 7.6.3.3 "Algorithm 2": the file's own encryption key,
/// derived from the (empty) user password padded to 32 bytes, the
/// owner-password hash `/O`, `/P`'s own permission bits, the
/// document's first `/ID` element, and - revision 4+ with
/// `/EncryptMetadata false` - a trailing all-ones marker. `/R 3`
/// onward re-hashes the first `key_len` bytes of the digest through
/// MD5 fifty more times, deliberately slow by the spec's own design.
fn pdf_compute_file_key(
    o: &[u8],
    p: i32,
    id0: &[u8],
    r: i64,
    key_len: usize,
    encrypt_metadata: bool,
) -> Vec<u8> {
    let mut input = Vec::with_capacity(32 + o.len() + 4 + id0.len() + 4);
    input.extend_from_slice(&PDF_PASSWORD_PAD);
    input.extend_from_slice(o);
    input.extend_from_slice(&p.to_le_bytes());
    input.extend_from_slice(id0);
    if r >= 4 && !encrypt_metadata {
        input.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    }
    let mut digest = pdf_crypto::md5(&input).to_vec();
    if r >= 3 {
        for _ in 0..50 {
            digest = pdf_crypto::md5(&digest[..key_len]).to_vec();
        }
    }
    digest.truncate(key_len);
    digest
}

/// ISO 32000-1 7.6.3.4 "Algorithm 4" (`/R 2`): confirms an empty user
/// password by recomputing `/U` - RC4 of the bare padding string
/// under the file key - and comparing the full 32 bytes.
fn pdf_compute_u_r2(key: &[u8]) -> Vec<u8> {
    pdf_crypto::rc4(key, &PDF_PASSWORD_PAD)
}

/// ISO 32000-1 7.6.3.4 "Algorithm 5" (`/R 3`/`/R 4`): recomputes
/// `/U`'s own leading 16 bytes (MD5 of the padding string plus
/// `/ID[0]`, RC4-encrypted once under the file key and then 19 more
/// times under that key XORed byte-for-byte with the iteration
/// number) - the spec leaves `/U`'s trailing 16 bytes arbitrary at
/// creation time, so only the first 16 are ever meaningful to check.
fn pdf_compute_u_r34(key: &[u8], id0: &[u8]) -> Vec<u8> {
    let mut input = Vec::with_capacity(32 + id0.len());
    input.extend_from_slice(&PDF_PASSWORD_PAD);
    input.extend_from_slice(id0);
    let digest = pdf_crypto::md5(&input);
    let mut result = pdf_crypto::rc4(key, &digest);
    for i in 1u8..=19 {
        let xored: Vec<u8> = key.iter().map(|b| b ^ i).collect();
        result = pdf_crypto::rc4(&xored, &result);
    }
    result
}

/// Which cipher the Standard Security Handler actually uses once the
/// file key is known - resolved once in `setup_encryption` from
/// `/V`/`/CF`, not re-derived per object. `Aes256` (`/V` 5, "AESV3")
/// is the one variant that skips Algorithm 1's per-object key mixing
/// entirely - see `PdfEncryption::decrypt`'s own doc comment for why.
#[derive(Clone, Copy, PartialEq)]
enum PdfCipher {
    Rc4,
    Aes128,
    Aes256,
}

/// One document's own resolved decryption state - the file key
/// (already derived assuming an empty user password) plus which
/// cipher every stream actually uses. `object_key` is ISO 32000-1
/// 7.6.2 "Algorithm 1": every object gets its own key, the file key
/// mixed with that object's own (number, generation) pair (and, for
/// AES-128, a fixed 4-byte salt - purely so an object's RC4 and AES
/// keys can never coincide, not a secret). `/V` 5 (AES-256) drops
/// this per-object mixing step entirely, per ISO 32000-2 7.6.2's own
/// note that Algorithm 1 no longer applies once the file itself
/// already uses a 256-bit key derived from a real password-based
/// KDF - every stream/string is encrypted directly under the file
/// key.
struct PdfEncryption {
    file_key: Vec<u8>,
    cipher: PdfCipher,
}

impl PdfEncryption {
    fn object_key(&self, num: u32, gen_num: u16) -> Vec<u8> {
        let mut input = self.file_key.clone();
        input.extend_from_slice(&num.to_le_bytes()[..3]);
        input.extend_from_slice(&gen_num.to_le_bytes()[..2]);
        if self.cipher == PdfCipher::Aes128 {
            input.extend_from_slice(b"sAlT");
        }
        let digest = pdf_crypto::md5(&input);
        let n = (self.file_key.len() + 5).min(16);
        digest[..n].to_vec()
    }

    fn decrypt(&self, num: u32, gen_num: u16, data: &[u8]) -> Result<Vec<u8>> {
        match self.cipher {
            PdfCipher::Rc4 => Ok(pdf_crypto::rc4(&self.object_key(num, gen_num), data)),
            PdfCipher::Aes128 => {
                pdf_crypto::aes_cbc_decrypt_pdf(&self.object_key(num, gen_num), data)
            }
            // No Algorithm 1 mixing at all - the file key itself is
            // the per-stream AES-256 key.
            PdfCipher::Aes256 => pdf_crypto::aes_cbc_decrypt_pdf(&self.file_key, data),
        }
    }
}

/// An open PDF with its cross-reference index resolved: the trailer
/// dict (merged newest-first across every `/Prev` update, so the
/// latest `/Root` always wins) plus one entry per object number. The
/// file itself is never buffered whole - every object and stream is
/// read on demand with `Seek`+`read_exact`, the same page-at-a-time
/// discipline SQLite's own reader already established for its own
/// page-graph walks. Decoded object streams are the one thing cached
/// (`objstm_cache`), since one stream routinely backs dozens of
/// separate references and re-inflating it per lookup would redo the
/// same decompression once per reference. `encryption` is `None` for
/// the overwhelming majority of real files (no `/Encrypt` at all);
/// see `setup_encryption` for what it takes to populate it.
struct PdfReader {
    file: fs::File,
    file_len: u64,
    xref: BTreeMap<u32, XrefEntry>,
    trailer: BTreeMap<Vec<u8>, PdfObj>,
    objstm_cache: HashMap<u32, Vec<PdfObj>>,
    encryption: Option<PdfEncryption>,
    text_stats: PdfTextStats,
}

/// What page-text extraction couldn't fully decode, for
/// `columns_from_pdf` to disclose on the `text` column rather than
/// lose silently: codes read as U+FFFD, and Form XObjects whose text
/// was skipped because their content failed to decode.
#[derive(Default)]
struct PdfTextStats {
    unmapped_codes: usize,
    /// Why the first shown code that read as U+FFFD had no mapping,
    /// when that's known at font-build time (an unknown glyph name,
    /// an unassigned code).
    first_code_gap: Option<String>,
    /// Fonts that couldn't be built at all, by object (a font used on
    /// every page counts once), and why the first one failed.
    undecodable_fonts: HashSet<String>,
    first_font_failure: Option<String>,
    skipped_forms: usize,
    first_skip_reason: Option<String>,
}

impl PdfTextStats {
    fn note_code_gap(&mut self, reason: impl FnOnce() -> String) {
        if self.first_code_gap.is_none() {
            self.first_code_gap = Some(reason());
        }
    }
}

/// The innermost message of an error's cause chain - the actual
/// problem, without the "failed reading page N of <path>" context
/// wrapped around it on the way up.
fn root_cause(e: &Error) -> &str {
    let mut cur = e;
    while let Some(next) = cur.source.as_deref() {
        cur = next;
    }
    &cur.message
}

/// An error message without the leading `"<path>" ` every reader error
/// carries - the notes it's quoted into already belong to that file.
fn without_path_prefix(message: &str, path: &Path) -> String {
    let prefix = format!("{path:?} ");
    message.strip_prefix(&prefix).unwrap_or(message).to_string()
}

/// The stand-in for a font `build_font` couldn't build (no usable
/// encoding, an empty ToUnicode, a malformed font dictionary, or a
/// name missing from the resources): every code reads as U+FFFD -
/// counted like any other unmapped code - so one unmappable font (a
/// bullet or barcode font, typically) costs only its own text rather
/// than the whole document. A composite Identity font keeps its real
/// two-byte width, so each of its codes is one U+FFFD, not two.
/// An `Identity-V` font's vertical advance per unit of font size: its
/// descendant CIDFont's `/DW2 [v w1y]` second entry, negated and
/// divided by 1000, else 1 - the default `[880 -1000]` (ISO 32000-1
/// 9.7.4.3). Per-glyph `/W2` overrides aren't read: CJK glyphs, the
/// only ones written vertically in practice, all take the default.
fn vertical_advance(reader: &mut PdfReader, dict: &BTreeMap<Vec<u8>, PdfObj>, path: &Path) -> f64 {
    let descendant = match dict.get(b"DescendantFonts".as_slice()) {
        Some(d) => match reader.resolve(d, 0, path) {
            Ok(PdfObj::Array(items)) => match items.first() {
                Some(first) => reader.resolve(first, 0, path).ok(),
                None => None,
            },
            _ => None,
        },
        None => None,
    };
    if let Some(PdfObj::Dict(d)) = descendant
        && let Some(dw2) = d.get(b"DW2".as_slice())
        && let Ok(PdfObj::Array(dw2)) = reader.resolve(dw2, 0, path)
        && let Some(w1y) = dw2.get(1).and_then(PdfObj::as_num)
        && w1y.is_finite()
        && w1y < 0.0
    {
        return -w1y / 1000.0;
    }
    1.0
}

fn undecodable_font(reader: &mut PdfReader, font_obj: Option<&PdfObj>, path: &Path) -> PdfFont {
    let table: [String; 256] = std::array::from_fn(|_| "\u{FFFD}".to_string());
    let mut vertical = false;
    let dict = match font_obj.map(|f| reader.resolve(f, 0, path)) {
        Some(Ok(PdfObj::Dict(d))) => Some(d),
        _ => None,
    };
    let width = match &dict {
        Some(d) if matches!(d.get(b"Subtype".as_slice()), Some(PdfObj::Name(s)) if s == b"Type0") => {
            match d
                .get(b"Encoding".as_slice())
                .map(|e| reader.resolve(e, 0, path))
            {
                Some(Ok(PdfObj::Name(n))) if n == b"Identity-H" || n == b"Identity-V" => {
                    vertical = n == b"Identity-V";
                    CodeWidth::Two
                }
                _ => CodeWidth::Variable,
            }
        }
        _ => CodeWidth::One,
    };
    // Its text is lost, but its glyphs still move the text position,
    // so the words around it still separate correctly.
    let advances = match &dict {
        Some(d) => font_advances(reader, d, &table, path),
        None => Advances::Simple(Box::new([0.5; 256])),
    };
    PdfFont {
        cmap: HashMap::new(),
        table,
        width,
        advances,
        vertical: match (&dict, vertical) {
            (Some(d), true) => Some(vertical_advance(reader, d, path)),
            _ => None,
        },
    }
}

impl PdfReader {
    fn open(path: &Path) -> Result<Self> {
        let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
        let file_len = file
            .metadata()
            .with_context(|| format!("failed to stat {path:?}"))?
            .len();
        if file_len < 8 {
            bail!("{path:?} is too small to be a PDF file");
        }
        let mut reader = PdfReader {
            file,
            file_len,
            xref: BTreeMap::new(),
            trailer: BTreeMap::new(),
            objstm_cache: HashMap::new(),
            encryption: None,
            text_stats: PdfTextStats::default(),
        };
        // The header lives in the first bytes (`%PDF-1.x`); some
        // writers prepend garbage (a BOM, transfer noise), so the
        // first kilobyte is searched rather than only byte zero -
        // anything without the magic anywhere up there is not a PDF,
        // not a truncated one.
        let head_len = file_len.min(1024);
        let mut head = vec![0u8; head_len as usize];
        use std::io::{Read as _, Seek as _};
        reader.file.seek(std::io::SeekFrom::Start(0))?;
        reader.file.read_exact(&mut head)?;
        if !head.windows(5).any(|w| w == b"%PDF-") {
            bail!("{path:?} doesn't look like a PDF file - no %PDF- magic");
        }
        let startxref = Self::find_startxref(&mut reader.file, file_len)?;
        reader.walk_xref_chain(startxref, path)?;
        if let Some(enc) = reader.trailer.get(b"Encrypt".as_slice()).cloned()
            && !matches!(enc, PdfObj::Null)
        {
            reader.encryption = Some(reader.setup_encryption(&enc, path)?);
        }
        Ok(reader)
    }

    /// Resolves `/Encrypt` into live decryption state, assuming an
    /// empty user password - the overwhelming common real-world
    /// shape for a PDF this tool is ever pointed at: a document
    /// "protected" purely to restrict printing/copying/editing (a
    /// real *owner* password, but no *user* password at all) opens
    /// exactly the way any PDF viewer's plain "open the file" flow
    /// already does, with nothing a human would ever need to type
    /// in. Scoped to the Standard Security Handler's classic
    /// revisions - `/V` 1/2 (RC4, `/R` 2/3) and `/V` 4 (RC4 or
    /// AES-128 "AESV2", `/R` 4) - since that's every encrypted file
    /// this project's own real-world corpus sweep ever found; `/V` 5
    /// (AES-256, `/R` 5/6) needs a second, SHA-256/384/512-based key
    /// derivation this project doesn't hand-roll yet, and is a
    /// disclosed, not-yet-implemented gap - see Known limitations.
    /// A genuine non-empty user password fails the `/U` check
    /// (Algorithm 4/5) and refuses cleanly, distinctly, rather than
    /// silently decrypting every stream to garbage with the wrong
    /// key.
    fn setup_encryption(&mut self, enc_ref: &PdfObj, path: &Path) -> Result<PdfEncryption> {
        let dict = match self.resolve(enc_ref, 0, path)? {
            PdfObj::Dict(d) => d,
            _ => bail!("{path:?} has a malformed /Encrypt dictionary"),
        };
        if !matches!(dict.get(b"Filter".as_slice()), Some(PdfObj::Name(n)) if n == b"Standard") {
            bail!("{path:?} uses a non-Standard PDF security handler - unsupported");
        }
        let v = dict
            .get(b"V".as_slice())
            .and_then(PdfObj::as_int)
            .unwrap_or(0);
        let r = dict
            .get(b"R".as_slice())
            .and_then(PdfObj::as_int)
            .ok_or_else(|| anyhow!("{path:?} has an /Encrypt dictionary without /R"))?;
        let u = match dict.get(b"U".as_slice()) {
            Some(PdfObj::Str(b)) => b.clone(),
            _ => bail!("{path:?} has an /Encrypt dictionary without /U"),
        };

        if (5..=6).contains(&r) {
            return Self::setup_encryption_v5(&dict, &u, r, path);
        }
        if !(2..=4).contains(&r) {
            bail!(
                "{path:?} uses PDF encryption revision {r} - not a revision \
                     this reader recognizes at all"
            );
        }
        let o = match dict.get(b"O".as_slice()) {
            Some(PdfObj::Str(b)) => b.clone(),
            _ => bail!("{path:?} has an /Encrypt dictionary without /O"),
        };
        let p = dict
            .get(b"P".as_slice())
            .and_then(PdfObj::as_int)
            .ok_or_else(|| anyhow!("{path:?} has an /Encrypt dictionary without /P"))?
            as i32;
        let id0 = match self.trailer.get(b"ID".as_slice()) {
            Some(PdfObj::Array(items)) => match items.first() {
                Some(PdfObj::Str(b)) => b.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let encrypt_metadata = !matches!(
            dict.get(b"EncryptMetadata".as_slice()),
            Some(PdfObj::Bool(false))
        );
        let key_len_bits = dict
            .get(b"Length".as_slice())
            .and_then(PdfObj::as_int)
            .unwrap_or(40);
        let key_len = (key_len_bits / 8).clamp(5, 16) as usize;

        let cipher = if v >= 4 {
            // `/CF /StdCF /CFM` names the real cipher; every file
            // this project's own corpus sweep found names /StdCF for
            // both /StmF and /StrF - anything naming a different
            // filter, or a /CFM other than AESV2/V2, is a disclosed
            // gap rather than a guess.
            let cfm = dict.get(b"CF".as_slice()).and_then(|c| {
                if let PdfObj::Dict(cf) = c {
                    cf.get(b"StdCF".as_slice())
                } else {
                    None
                }
            });
            let cfm = match cfm {
                Some(PdfObj::Dict(d)) => d.get(b"CFM".as_slice()),
                _ => None,
            };
            match cfm {
                Some(PdfObj::Name(n)) if n == b"AESV2" => PdfCipher::Aes128,
                Some(PdfObj::Name(n)) if n == b"V2" => PdfCipher::Rc4,
                Some(PdfObj::Name(n)) if n == b"Identity" => {
                    bail!("{path:?} declares an Identity crypt filter - nothing to decrypt")
                }
                _ => bail!(
                    "{path:?} uses an unsupported /V 4 crypt filter - only \
                         AESV2/V2 are supported"
                ),
            }
        } else {
            PdfCipher::Rc4
        };

        let file_key = pdf_compute_file_key(&o, p, &id0, r, key_len, encrypt_metadata);
        let valid = if r == 2 {
            pdf_compute_u_r2(&file_key) == u
        } else {
            let expected = pdf_compute_u_r34(&file_key, &id0);
            u.len() >= 16 && expected[..16] == u[..16]
        };
        if !valid {
            bail!(
                "{path:?} is encrypted with a real user password - can't \
                     decrypt without it"
            );
        }
        Ok(PdfEncryption { file_key, cipher })
    }

    /// `/V` 5 (`/R` 5 or 6, AES-256 "AESV3") - a structurally
    /// different key-derivation scheme from classic `/V` 1/2/4
    /// (ISO 32000-2 7.6.4.3.3/7.6.4.3.4, "Algorithm 2.A"/"Algorithm
    /// 2.B"), not just a wider key. There's no `/O`/`/P`/`/ID`-mixing
    /// Algorithm 2 here at all: `/U` (48 bytes - a 32-byte hash, an
    /// 8-byte validation salt, an 8-byte key salt) and `/UE` (32
    /// bytes of raw AES-256-CBC ciphertext, no PKCS#7 padding) are
    /// the only fields this reader's own empty-user-password-only
    /// scope ever needs: hash the empty password against the
    /// validation salt and compare to `/U`'s own leading 32 bytes
    /// (the real password check); hash it again against the key
    /// salt to get an intermediate key; AES-256-CBC-decrypt `/UE`
    /// under that intermediate key with a zero IV to recover the
    /// real file key directly - never mixed with any per-object
    /// state the way classic Algorithm 1 mixes the classic file key
    /// (see `PdfEncryption::decrypt`'s own doc comment). `/R` 5 and
    /// 6 differ only in which hash function `hardened_hash` uses
    /// (a single SHA-256 round for 5, the full 64-round "hardened
    /// hash" mixing loop for 6) - both verified against real,
    /// `pikepdf`-encrypted files before being trusted, not just the
    /// newer revision.
    fn setup_encryption_v5(
        dict: &BTreeMap<Vec<u8>, PdfObj>,
        u: &[u8],
        r: i64,
        path: &Path,
    ) -> Result<PdfEncryption> {
        let ue = match dict.get(b"UE".as_slice()) {
            Some(PdfObj::Str(b)) => b.clone(),
            _ => bail!("{path:?} has an /Encrypt dictionary without /UE"),
        };
        if u.len() != 48 {
            bail!("{path:?} has a malformed /U (expected 48 bytes for /V 5)");
        }
        if ue.len() != 32 {
            bail!("{path:?} has a malformed /UE (expected 32 bytes for /V 5)");
        }
        let validation_salt = &u[32..40];
        let key_salt = &u[40..48];
        let password: &[u8] = b"";
        let check = pdf_crypto::hardened_hash(password, validation_salt, b"", r);
        if check != u[0..32] {
            bail!(
                "{path:?} is encrypted with a real user password - can't \
                     decrypt without it"
            );
        }
        let intermediate_key = pdf_crypto::hardened_hash(password, key_salt, b"", r);
        let file_key = pdf_crypto::aes_cbc_decrypt_no_padding(&intermediate_key, &[0u8; 16], &ue);
        Ok(PdfEncryption {
            file_key,
            cipher: PdfCipher::Aes256,
        })
    }

    /// The byte offset of the live cross-reference section: the last
    /// `startxref` in the file, with its integer on the following
    /// line. Only the tail is ever read (at most 2 KiB), never the
    /// whole file - trailers can legally be followed by garbage
    /// (`%%EOF` plus anything), so searching backward from the end is
    /// the correct rule, not parsing forward from the start.
    fn find_startxref(file: &mut fs::File, file_len: u64) -> Result<u64> {
        use std::io::{Read as _, Seek as _};
        let tail_len = file_len.min(2048);
        let mut tail = vec![0u8; tail_len as usize];
        file.seek(std::io::SeekFrom::End(-(tail_len as i64)))?;
        file.read_exact(&mut tail)?;
        let marker = tail
            .windows(9)
            .rposition(|w| w == b"startxref")
            .ok_or_else(|| anyhow!("no startxref found - not a readable PDF"))?;
        let mut lexer = PdfLexer::new(&tail[marker + 9..]);
        lexer
            .parse_int_at()
            .map(|n| n as u64)
            .map_err(|_| anyhow!("malformed startxref offset - not a readable PDF"))
    }

    /// Follows one xref section plus every `/Prev` update behind it
    /// (newest first - the first `/Root` seen wins, since it names the
    /// live document catalog). A visited-set plus an update cap keeps
    /// a cyclic or absurd `/Prev` chain from looping forever: real
    /// incremental updates are a handful of links, never dozens.
    fn walk_xref_chain(&mut self, mut offset: u64, path: &Path) -> Result<()> {
        use std::io::{Read as _, Seek as _};
        let mut seen_offsets = std::collections::HashSet::new();
        for _ in 0..64 {
            if offset >= self.file_len || !seen_offsets.insert(offset) {
                bail!("{path:?} has a broken cross-reference chain");
            }
            self.file.seek(std::io::SeekFrom::Start(offset))?;
            let mut head = [0u8; 4];
            self.file
                .read_exact(&mut head)
                .with_context(|| format!("{path:?} has a truncated cross-reference section"))?;
            // An xref *stream* is a regular indirect object, told
            // apart from the `xref` keyword by its leading digit
            // (every object header starts `N G obj`).
            if head[0].is_ascii_digit() {
                let (_, value) = self.load_object_at(offset, path)?;
                let (dict, data) = match value {
                    PdfObj::Stream { dict, data } => (dict, data),
                    _ => bail!("{path:?} has a broken cross-reference stream"),
                };
                let prev = dict.get(b"Prev".as_slice()).and_then(PdfObj::as_int);
                self.read_xref_stream(&dict, &data, path)?;
                self.merge_trailer_dict(&dict);
                match prev {
                    Some(p) if p >= 0 => offset = p as u64,
                    _ => break,
                }
            } else {
                if &head != b"xref" {
                    // Some writers (scanners, merge tools) emit a bare
                    // trailer dict where the xref section belongs - no
                    // `xref` keyword at all. If the bytes there parse
                    // as a dict holding /Root, it names the live
                    // catalog exactly like a real trailer; with no
                    // index anywhere, the offsets are rebuilt by
                    // scanning for object headers (below). Anything
                    // else is still a clean refusal, not a guess.
                    match self.read_bare_trailer(offset, path)? {
                        Some(trailer) => {
                            let prev = trailer.get(b"Prev".as_slice()).and_then(PdfObj::as_int);
                            self.merge_trailer_dict(&trailer);
                            if self.xref.is_empty() {
                                self.rebuild_xref_by_scan(path)?;
                            }
                            match prev {
                                Some(p) if p > 0 => offset = p as u64,
                                _ => break,
                            }
                        }
                        None => bail!("{path:?} has a broken cross-reference section"),
                    }
                    continue;
                }
                let trailer = self.read_xref_table(path)?;
                let prev = trailer.get(b"Prev".as_slice()).and_then(PdfObj::as_int);
                self.merge_trailer_dict(&trailer);
                match prev {
                    Some(p) if p > 0 => offset = p as u64,
                    _ => break,
                }
            }
        }
        if !self.trailer.contains_key(b"Root".as_slice()) {
            bail!("{path:?} has no document catalog (/Root) in its trailer");
        }
        Ok(())
    }

    /// Reads a bare trailer dict sitting where an xref section was
    /// expected (see above): parses `<<...>>` from a bounded window
    /// and returns it only if it actually holds `/Root` - otherwise
    /// `None`, and the caller keeps its refusal. `None` also covers a
    /// dict that runs past the window cap (genuinely too big to be a
    /// trailer, not worth an unbounded read for a fallback path).
    fn read_bare_trailer(
        &mut self,
        offset: u64,
        path: &Path,
    ) -> Result<Option<BTreeMap<Vec<u8>, PdfObj>>> {
        let window = self.read_at(offset, 8192.min((self.file_len - offset) as usize), path)?;
        if !window.starts_with(b"<<") {
            return Ok(None);
        }
        let mut lexer = PdfLexer::new(&window);
        match lexer.parse_object(0) {
            Ok(PdfObj::Dict(d)) if d.contains_key(b"Root".as_slice()) => Ok(Some(d)),
            Ok(_) => Ok(None),
            Err(_) => Ok(None),
        }
    }

    /// Rebuilds a missing index by scanning for `N G obj` headers
    /// (the standard fallback real readers apply to index-less
    /// files). One forward pass in 1 MiB chunks with a 32-byte
    /// overlap (headers are far shorter); only the offset map is
    /// retained, never file content. First occurrence wins - a
    /// rebuilt index has no update ordering to honor. A candidate
    /// header parses its two integers strictly (digits only, real
    /// `obj` boundary after) so binary payloads containing
    /// digit-like runs can't fabricate entries; anything failing
    /// that check is skipped, not trusted.
    fn rebuild_xref_by_scan(&mut self, path: &Path) -> Result<()> {
        use std::io::{Read as _, Seek as _};
        const CHUNK: u64 = 1024 * 1024;
        const OVERLAP: usize = 32;
        let mut carry: Vec<u8> = Vec::new();
        let mut base = 0u64;
        while base < self.file_len {
            let len = CHUNK.min(self.file_len - base) as usize;
            let mut buf = vec![0u8; len];
            self.file.seek(std::io::SeekFrom::Start(base))?;
            self.file.read_exact(&mut buf)?;
            let mut window = std::mem::take(&mut carry);
            let window_base = base - window.len() as u64;
            window.extend_from_slice(&buf);
            let mut i = 0;
            while i < window.len() {
                if !window[i].is_ascii_digit() {
                    i += 1;
                    continue;
                }
                let mut j = i;
                while window.get(j).is_some_and(|b| b.is_ascii_digit()) {
                    j += 1;
                }
                let after_num = j;
                while window.get(j).is_some_and(|b| b.is_ascii_whitespace()) {
                    j += 1;
                }
                let mut k = j;
                while window.get(k).is_some_and(|b| b.is_ascii_digit()) {
                    k += 1;
                }
                if k == j {
                    i = after_num;
                    continue;
                }
                while window.get(k).is_some_and(|b| b.is_ascii_whitespace()) {
                    k += 1;
                }
                if window.get(k..k + 3) == Some(b"obj".as_slice())
                    && window.get(k + 3).is_none_or(|b| !b.is_ascii_alphanumeric())
                {
                    let num = std::str::from_utf8(&window[i..after_num])
                        .ok()
                        .and_then(|s| s.parse::<u32>().ok());
                    let gen_ok = std::str::from_utf8(&window[j..k])
                        .ok()
                        .is_some_and(|s| s.parse::<u32>().is_ok());
                    if let Some(num) = num
                        && gen_ok
                    {
                        let at = window_base + i as u64;
                        self.xref.entry(num).or_insert(XrefEntry::Offset(at));
                    }
                    i = k + 3;
                } else {
                    i = after_num;
                }
            }
            carry = window[window.len().saturating_sub(OVERLAP)..].to_vec();
            base += len as u64;
        }
        if self.xref.is_empty() {
            bail!("{path:?} has no readable objects to rebuild an index from");
        }
        Ok(())
    }

    /// Folds one section's trailer keys into the merged trailer:
    /// first-seen `/Root` wins (sections walk newest-first),
    /// `/Encrypt` is sticky (any update declaring it counts).
    fn merge_trailer_dict(&mut self, trailer: &BTreeMap<Vec<u8>, PdfObj>) {
        if !self.trailer.contains_key(b"Root".as_slice())
            && let Some(root) = trailer.get(b"Root".as_slice())
        {
            self.trailer.insert(b"Root".to_vec(), root.clone());
        }
        if let Some(enc) = trailer.get(b"Encrypt".as_slice())
            && !matches!(enc, PdfObj::Null)
            && !self.trailer.contains_key(b"Encrypt".as_slice())
        {
            self.trailer.insert(b"Encrypt".to_vec(), enc.clone());
        }
        // `/ID` (the document's own file-identifier pair) is never
        // itself needed to walk the xref chain, but it feeds directly
        // into the Standard Security Handler's own key derivation
        // (Algorithm 2/4/5) once `/Encrypt` is found - same
        // newest-update-wins rule as `/Root`/`/Encrypt` above.
        if let Some(id) = trailer.get(b"ID".as_slice())
            && !self.trailer.contains_key(b"ID".as_slice())
        {
            self.trailer.insert(b"ID".to_vec(), id.clone());
        }
        // `/Info`: the document-information dictionary (author, ...).
        if let Some(info) = trailer.get(b"Info".as_slice())
            && !matches!(info, PdfObj::Null)
            && !self.trailer.contains_key(b"Info".as_slice())
        {
            self.trailer.insert(b"Info".to_vec(), info.clone());
        }
    }

    /// The document-information strings a person typed or a tool
    /// stamped - author and the like - as (key, text), in a fixed
    /// order. Best-effort: nothing resolvable is an empty list.
    fn document_info(&mut self, path: &Path) -> Vec<(String, String)> {
        let Some(info) = self.trailer.get(b"Info".as_slice()).cloned() else {
            return Vec::new();
        };
        let Some(PdfObj::Dict(d)) = self.resolve_plain(&info, path).ok().flatten() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for key in [
            "Author",
            "Title",
            "Subject",
            "Creator",
            "Producer",
            "CreationDate",
        ] {
            if let Some(PdfObj::Str(c)) = d.get(key.as_bytes()) {
                let text = decode_text_string(c);
                let text = text.trim();
                if !text.is_empty() {
                    out.push((key.to_ascii_lowercase(), text.to_string()));
                }
            }
        }
        out
    }

    /// Reads one classic `xref` subsection run at the current position
    /// (just past the keyword): `first count` headers with fixed
    /// 20-byte entries, then the `trailer` dictionary, which is
    /// returned for merging. Entry offsets past end-of-file are
    /// refused outright - a forward reference into nonexistent bytes
    /// can never resolve to anything real. The whole run is bounded
    /// (a 64 KiB window, grown only while a subsection header is cut
    /// in half by the window edge), so a corrupt count field cannot
    /// force an unbounded read.
    fn read_xref_table(&mut self, path: &Path) -> Result<BTreeMap<Vec<u8>, PdfObj>> {
        use std::io::{Read as _, Seek as _};
        let base = self.file.stream_position()?;
        let remaining = (self.file_len - base.min(self.file_len)) as usize;
        // Subsection headers are two small integers; a 4 KiB first
        // window already holds any real one, and growth only ever
        // covers a header split across the window edge - past 1 MiB
        // of "header" the file is corrupt, not unlucky.
        let mut window_len = remaining.min(4096);
        loop {
            let mut window = vec![0u8; window_len];
            self.file.seek(std::io::SeekFrom::Start(base))?;
            self.file
                .read_exact(&mut window)
                .with_context(|| format!("{path:?} has a truncated cross-reference table"))?;
            // Subsections and trailer parse from the same window, and
            // *both* can outgrow it: linearized files carry large
            // trailers (/ID, /Info, /Prev chains) that sail past 4 KiB
            // while the subsections fit. An earlier draft only retried
            // subsection truncation and parsed the trailer once, so
            // every big-trailer file died here with "unterminated
            // dictionary" - caught by real lecture-slide PDFs, never
            // by a synthetic fixture. When the window already covers
            // everything to end-of-file the error is genuine, so the
            // original surfaces instead of the generic fallback.
            let attempt: Result<BTreeMap<Vec<u8>, PdfObj>> = (|| {
                let mut lexer = PdfLexer::new(&window);
                if !Self::parse_xref_subsections(&mut lexer, &mut self.xref, self.file_len)? {
                    bail!("cross-reference window ended mid-subsection");
                }
                lexer.skip_ws();
                lexer.expect(b"trailer")?;
                match lexer.parse_object(0)? {
                    PdfObj::Dict(trailer) => Ok(trailer),
                    _ => bail!("{path:?} has a broken trailer dictionary"),
                }
            })();
            match attempt {
                Ok(trailer) => return Ok(trailer),
                Err(e) => {
                    if window_len >= remaining {
                        return Err(e);
                    }
                    if window_len >= 1024 * 1024 {
                        bail!("{path:?} has a broken cross-reference table");
                    }
                    window_len = (window_len * 2).min(remaining).min(1024 * 1024);
                }
            }
        }
    }

    /// Parses subsection headers and their entries from an in-memory
    /// window, stopping at (not consuming) the `trailer` keyword.
    /// Returns `true` once `trailer` is reached; `false` means the
    /// window ended mid-subsection and the caller should grow it and
    /// retry. Entry text is matched structurally (10 digits, space, 5
    /// digits, space, `f`/`n`, line break), not with fixed byte
    /// offsets past the counts - real files vary the EOL shape
    /// (`\r\n` vs `\n`), and a rigid 20-byte stride misreads every
    /// entry after the first `\n`-only one.
    fn parse_xref_subsections(
        lexer: &mut PdfLexer<'_>,
        xref: &mut BTreeMap<u32, XrefEntry>,
        file_len: u64,
    ) -> Result<bool> {
        loop {
            lexer.skip_ws();
            if lexer.data[lexer.pos..].starts_with(b"trailer") {
                return Ok(true);
            }
            if lexer.pos >= lexer.data.len() {
                return Ok(false);
            }
            let first = lexer.parse_int_at()? as u64;
            let count = lexer.parse_int_at()?;
            if count < 0 || first > u32::MAX as u64 {
                bail!("malformed cross-reference subsection header");
            }
            for i in 0..count as u64 {
                lexer.skip_ws();
                let entry = lexer
                    .data
                    .get(lexer.pos..lexer.pos + 18)
                    .ok_or_else(|| anyhow!("truncated cross-reference entry"))?;
                let offset: u64 = std::str::from_utf8(&entry[0..10])
                    .map_err(|_| anyhow!("malformed cross-reference entry"))?
                    .parse()
                    .map_err(|_| anyhow!("malformed cross-reference entry"))?;
                if entry[10] != b' ' || entry[16] != b' ' {
                    bail!("malformed cross-reference entry");
                }
                let _gen: u32 = std::str::from_utf8(&entry[11..16])
                    .map_err(|_| anyhow!("malformed cross-reference entry"))?
                    .parse()
                    .map_err(|_| anyhow!("malformed cross-reference entry"))?;
                let kind = entry[17];
                lexer.pos += 18;
                // One line break, either shape - consumed, never
                // counted as part of the next entry.
                if lexer.data.get(lexer.pos) == Some(&b'\r') {
                    lexer.pos += 1;
                }
                if lexer.data.get(lexer.pos) == Some(&b'\n') {
                    lexer.pos += 1;
                }
                if kind != b'f' && kind != b'n' {
                    bail!("malformed cross-reference entry");
                }
                let Some(num) = first
                    .checked_add(i)
                    .filter(|n| *n <= u32::MAX as u64)
                    .map(|n| n as u32)
                else {
                    continue;
                };
                if kind == b'n' {
                    if offset >= file_len {
                        bail!("cross-reference points past end of file");
                    }
                    // First-writer-wins: sections walk newest-first,
                    // so an older update must never overwrite what a
                    // newer one already recorded. Xref streams merge
                    // through the same rule below.
                    xref.entry(num).or_insert(XrefEntry::Offset(offset));
                } else {
                    xref.entry(num).or_insert(XrefEntry::Free);
                }
            }
            if lexer.pos >= lexer.data.len() {
                return Ok(false);
            }
        }
    }

    /// Parses an xref *stream's* binary entries: `/W` gives the three
    /// field widths (a zero-width type field defaults to type 1 -
    /// uncompressed - per the spec), `/Index` selects the covered
    /// object ranges (defaulting to the whole `[0 /Size)` run), and
    /// each entry decodes by its leading type byte: 0 = free,
    /// 1 = offset + generation, 2 = object-stream number + index
    /// within it. Same first-writer-wins merge rule as classic
    /// tables. An overlong `/Index` run is truncated to `/Size`
    /// rather than trusted: entry bytes past the declared size are,
    /// by construction, not real entries.
    fn read_xref_stream(
        &mut self,
        dict: &BTreeMap<Vec<u8>, PdfObj>,
        data: &[u8],
        path: &Path,
    ) -> Result<()> {
        let widths = match dict.get(b"W".as_slice()) {
            Some(PdfObj::Array(items)) if items.len() == 3 => {
                let mut w = [0usize; 3];
                for (i, item) in items.iter().enumerate() {
                    w[i] = item.as_int().filter(|&n| n >= 0).unwrap_or(0) as usize;
                    if w[i] > 8 {
                        bail!("{path:?} has an impossible cross-reference width");
                    }
                }
                w
            }
            _ => bail!("{path:?} has a cross-reference stream without /W"),
        };
        let size = dict
            .get(b"Size".as_slice())
            .and_then(PdfObj::as_int)
            .filter(|&n| n >= 0)
            .ok_or_else(|| anyhow!("{path:?} has a cross-reference stream without /Size"))?
            as u64;
        let index: Vec<u64> = match dict.get(b"Index".as_slice()) {
            Some(PdfObj::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_int()
                        .filter(|&n| n >= 0)
                        .map(|n| n as u64)
                        .ok_or_else(|| anyhow!("malformed /Index in a cross-reference stream"))
                })
                .collect::<Result<Vec<_>>>()?,
            _ => vec![0, size],
        };
        if !index.len().is_multiple_of(2) {
            bail!("{path:?} has a malformed /Index in a cross-reference stream");
        }
        let entry_len = widths[0] + widths[1] + widths[2];
        if entry_len == 0 {
            bail!("{path:?} has a cross-reference stream with zero-width entries");
        }
        let mut cursor = 0usize;
        let mut field = |width: usize| -> Result<u64> {
            if width == 0 {
                return Ok(0);
            }
            let bytes = data
                .get(cursor..cursor + width)
                .ok_or_else(|| anyhow!("{path:?} has a truncated cross-reference stream"))?;
            cursor += width;
            let mut value = 0u64;
            for &b in bytes {
                value = value * 256 + u64::from(b);
            }
            Ok(value)
        };
        for chunk in index.as_chunks::<2>().0 {
            let (mut first, mut count) = (chunk[0], chunk[1]);
            if first >= size {
                continue;
            }
            count = count.min(size - first);
            for _ in 0..count {
                let entry_type = if widths[0] == 0 { 1 } else { field(widths[0])? };
                let f1 = field(widths[1])?;
                let f2 = field(widths[2])?;
                let num = first as u32;
                first += 1;
                match entry_type {
                    0 => {
                        self.xref.entry(num).or_insert(XrefEntry::Free);
                    }
                    1 => {
                        if f1 >= self.file_len {
                            bail!("cross-reference points past end of file");
                        }
                        self.xref.entry(num).or_insert(XrefEntry::Offset(f1));
                    }
                    2 => {
                        if f1 > u32::MAX as u64 || f2 > usize::MAX as u64 {
                            bail!("cross-reference names an impossible object stream");
                        }
                        self.xref.entry(num).or_insert(XrefEntry::Compressed {
                            objstm: f1 as u32,
                            index: f2 as usize,
                        });
                    }
                    _ => bail!("{path:?} has an unknown cross-reference entry type"),
                }
            }
        }
        Ok(())
    }

    /// Reads one windowed slice of the file: `len` bytes at `offset`,
    /// refused outright past end-of-file rather than short-read.
    fn read_at(&mut self, offset: u64, len: usize, path: &Path) -> Result<Vec<u8>> {
        use std::io::{Read as _, Seek as _};
        if offset.saturating_add(len as u64) > self.file_len {
            bail!("{path:?} is truncated - an object runs past end of file");
        }
        let mut buf = vec![0u8; len];
        self.file.seek(std::io::SeekFrom::Start(offset))?;
        self.file.read_exact(&mut buf)?;
        Ok(buf)
    }

    /// Loads the object at an xref offset: `(number, value)`. The
    /// object header (`N G obj`) is matched structurally (with a
    /// trailing-boundary check so `object` never misreads as `obj`),
    /// then the value parses from a window that grows (8 KiB doubling
    /// to 4 MiB) only while the current window ends mid-value - a
    /// corrupt length or count field can never force an unbounded
    /// read, and a value that still fails at the cap surfaces its own
    /// parse error, not a truncation guess. Stream payloads are never
    /// part of the window: `/Length` (resolved first, and itself
    /// bounded by the file size) sizes one exact follow-up read
    /// instead.
    fn load_object_at(&mut self, offset: u64, path: &Path) -> Result<(u32, PdfObj)> {
        // Header first, from a small fixed window: `N G obj` plus the
        // value's own opening bytes are always within the first
        // kilobytes of any real object.
        let window = self.read_at(offset, 8192.min((self.file_len - offset) as usize), path)?;
        let mut header = PdfLexer::new(&window);
        let num = header
            .parse_int_at()
            .map(|n| n as u32)
            .map_err(|_| anyhow!("{path:?} has a broken object header"))?;
        let gen_num = header
            .parse_int_at()
            .map(|n| n as u16)
            .map_err(|_| anyhow!("{path:?} has a broken object header"))?;
        header.skip_ws();
        if !header.data[header.pos..].starts_with(b"obj")
            || header
                .data
                .get(header.pos + 3)
                .is_some_and(|b| b.is_ascii_alphanumeric())
        {
            bail!("{path:?} has a broken object header");
        }
        header.pos += 3;
        let value_start = header.pos;
        let mut window_len: usize = 8192;
        let parsed: Option<(PdfObj, usize)> = loop {
            let window = self.read_at(
                offset,
                window_len.min((self.file_len - offset) as usize),
                path,
            )?;
            // The header never moves: re-skip exactly what the fixed
            // window above already consumed.
            let mut lexer = PdfLexer::new(&window);
            lexer.pos = value_start.min(window.len());
            match lexer.parse_object(0) {
                Ok(value) => break Some((value, lexer.pos)),
                Err(_) => {
                    if window_len >= 4 * 1024 * 1024
                        || window_len >= (self.file_len - offset) as usize
                    {
                        break None;
                    }
                    window_len = (window_len * 2)
                        .min((self.file_len - offset) as usize)
                        .min(4 * 1024 * 1024);
                }
            }
        };
        let (mut value, value_end) = match parsed {
            Some(v) => v,
            None => {
                // Re-parse at the cap (or whole tail) so the surfaced
                // error describes the value, not the window boundary.
                let window = self.read_at(
                    offset,
                    window_len.min((self.file_len - offset) as usize),
                    path,
                )?;
                let mut lexer = PdfLexer::new(&window);
                lexer.pos = value_start.min(window.len());
                return lexer
                    .parse_object(0)
                    .map(|v| (num, v))
                    .with_context(|| format!("{path:?} has a broken object ({num} 0 obj)"));
            }
        };
        if let PdfObj::Dict(dict) = value {
            // A `stream` keyword right after the dictionary (one
            // optional EOL later) means payload follows; anything else
            // means a plain dictionary object.
            let window = self.read_at(
                offset,
                window_len.min((self.file_len - offset) as usize),
                path,
            )?;
            let mut lexer = PdfLexer::new(&window);
            lexer.pos = value_end.min(window.len());
            lexer.skip_ws();
            if lexer.data[lexer.pos..].starts_with(b"stream")
                && lexer
                    .data
                    .get(lexer.pos + 6)
                    .is_none_or(|b| !b.is_ascii_alphanumeric())
            {
                return self.load_stream(num, gen_num, dict, offset, lexer.pos + 6, path);
            }
            value = PdfObj::Dict(dict);
        }
        Ok((num, value))
    }

    /// Reads one stream's payload: `/Length` resolved first (an
    /// indirect length is ordinary, and anything past end-of-file is
    /// corruption, not a big stream), then exactly that many bytes
    /// after the `stream` EOL, then an `endstream` keyword preceded by
    /// at most one line break.
    fn load_stream(
        &mut self,
        num: u32,
        gen_num: u16,
        dict: BTreeMap<Vec<u8>, PdfObj>,
        offset: u64,
        dict_end: usize,
        path: &Path,
    ) -> Result<(u32, PdfObj)> {
        let length = match dict.get(b"Length".as_slice()) {
            Some(PdfObj::Int(n)) => *n,
            Some(other) => self
                .resolve(other, 0, path)?
                .as_int()
                .ok_or_else(|| anyhow!("{path:?} has a stream with a non-integer /Length"))?,
            None => bail!("{path:?} has a stream without /Length"),
        };
        if length < 0 || length as u64 > self.file_len {
            bail!("{path:?} has a stream with an impossible /Length");
        }
        // Exactly one EOL (`\r\n`, `\n`, or `\r`) separates the
        // keyword from the payload - consume it so `data` starts at
        // the real first payload byte.
        let mut data_start = offset + dict_end as u64;
        let eol = self.read_at(
            data_start,
            2.min((self.file_len - data_start) as usize),
            path,
        )?;
        if eol.first() == Some(&b'\r') {
            data_start += 1;
            if eol.get(1) == Some(&b'\n') {
                data_start += 1;
            }
        } else if eol.first() == Some(&b'\n') {
            data_start += 1;
        }
        let data = self.read_at(data_start, length as usize, path)?;
        let mut tail = self.read_at(
            data_start + length as u64,
            12.min((self.file_len - data_start - length as u64) as usize),
            path,
        )?;
        if tail.first() == Some(&b'\r') {
            tail.remove(0);
        }
        if tail.first() == Some(&b'\n') {
            tail.remove(0);
        }
        if !tail.starts_with(b"endstream") {
            bail!("{path:?} has a stream without endstream");
        }
        // Decrypt before the /Filter chain ever runs - a stream's raw
        // bytes are what the Standard Security Handler actually
        // encrypted, before any Flate/ASCII85/etc. filter is applied
        // on top. Cross-reference streams are the one stream type the
        // spec carves out as never encrypted (a reader has to be able
        // to walk the xref table before it even knows /Encrypt
        // exists) - by construction, every one of those is already
        // fully loaded during `walk_xref_chain`, before `self.
        // encryption` is ever populated in `open`, but the `/Type`
        // check here is kept as a second, direct guard in case some
        // other part of a document ever re-resolves that same object
        // by reference afterward.
        let data = match &self.encryption {
            Some(enc) if dict.get(b"Type".as_slice()) != Some(&PdfObj::Name(b"XRef".to_vec())) => {
                enc.decrypt(num, gen_num, &data)
                    .with_context(|| format!("decrypting stream in object {num}"))?
            }
            _ => data,
        };
        let decoded = self
            .decode_stream(&dict, data, path)
            .with_context(|| format!("decoding stream in object {num}"))?;
        Ok((
            num,
            PdfObj::Stream {
                dict,
                data: decoded,
            },
        ))
    }

    /// Resolves indirect references through the xref table (depth-
    /// guarded - self-referential `/Parent` chains and reference loops
    /// are real in corrupt files). A missing entry and a free slot
    /// both yield null, per the spec's own dangling-reference rule,
    /// rather than an error that would fail a file over one bad link.
    /// Anything else clones through untouched.
    fn resolve(&mut self, obj: &PdfObj, depth: usize, path: &Path) -> Result<PdfObj> {
        if depth > MAX_PDF_DEPTH {
            bail!("PDF references nested too deep - refusing rather than recursing without bound");
        }
        let num = match obj {
            PdfObj::Ref(n, _) => *n,
            _ => return Ok(obj.clone()),
        };
        match self.xref.get(&num).copied().unwrap_or(XrefEntry::Free) {
            XrefEntry::Free => Ok(PdfObj::Null),
            XrefEntry::Offset(offset) => {
                let (_, value) = self.load_object_at(offset, path)?;
                if matches!(value, PdfObj::Ref(_, _)) {
                    self.resolve(&value, depth + 1, path)
                } else {
                    Ok(value)
                }
            }
            XrefEntry::Compressed { objstm, index } => {
                let objects = self.load_objstm(objstm, path)?;
                objects
                    .get(index)
                    .cloned()
                    .ok_or_else(|| anyhow!("object stream index out of range"))
            }
        }
    }

    /// Decodes one object stream's payload into its object list:
    /// `N` (object, index) header pairs, then each object parsed at
    /// its own `First`-relative offset - independently, so one odd
    /// entry can't desync the rest. Decoded once per stream and
    /// cached (`objstm_cache`).
    fn load_objstm(&mut self, num: u32, path: &Path) -> Result<Vec<PdfObj>> {
        if let Some(cached) = self.objstm_cache.get(&num) {
            return Ok(cached.clone());
        }
        let offset = match self.xref.get(&num).copied().unwrap_or(XrefEntry::Free) {
            XrefEntry::Offset(o) => o,
            _ => bail!("object stream {num} is not directly addressable"),
        };
        let (_, value) = self.load_object_at(offset, path)?;
        let (dict, data) = match value {
            PdfObj::Stream { dict, data } => (dict, data),
            _ => bail!("object stream {num} is not a stream"),
        };
        let count =
            dict.get(b"N".as_slice())
                .and_then(PdfObj::as_int)
                .filter(|&n| n >= 0)
                .ok_or_else(|| anyhow!("object stream {num} is missing /N"))? as usize;
        let first = dict
            .get(b"First".as_slice())
            .and_then(PdfObj::as_int)
            .filter(|&n| n >= 0)
            .ok_or_else(|| anyhow!("object stream {num} is missing /First"))?
            as usize;
        // `load_object_at` (via `load_stream`) already ran this
        // payload through its `/Filter` chain - decoding here again
        // would inflate plaintext a second time. This double-decode
        // shipped unnoticed because the only objstm fixture at the
        // time was unfiltered (identity either way); the first real
        // Flate-filtered object stream failed on it, fixed here.
        let decoded = data;
        let mut header = PdfLexer::new(&decoded);
        let mut offsets = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            let obj_num = header.parse_int_at()?;
            let off = header.parse_int_at()?;
            if obj_num < 0 || off < 0 {
                bail!("object stream {num} has a malformed header");
            }
            offsets.push((obj_num as u32, off as usize));
        }
        let mut objects = Vec::with_capacity(count.min(1024));
        for (_, off) in &offsets {
            let at = first
                .checked_add(*off)
                .ok_or_else(|| anyhow!("object stream {num} has an out-of-range entry"))?;
            if at >= decoded.len() {
                bail!("object stream {num} has an out-of-range entry");
            }
            let mut lexer = PdfLexer::new(&decoded[at..]);
            objects.push(lexer.parse_object(0)?);
        }
        if objects.len() != count {
            bail!("object stream {num} has a malformed header");
        }
        self.objstm_cache.insert(num, objects.clone());
        Ok(objects)
    }

    /// Decodes a stream's payload through its `/Filter` chain (a bare
    /// name or an array, applied in order, each with its own optional
    /// `DecodeParms` entry): ASCIIHex, ASCII85, Flate (zlib-framed or,
    /// leniently, raw DEFLATE - see below), LZW, and RunLength. Anything
    /// else is a clean, specific error: the image-only codecs
    /// (DCT/CCITT/JBIG2) on a content stream mean the file, not this
    /// reader, is confused.
    fn decode_stream(
        &mut self,
        dict: &BTreeMap<Vec<u8>, PdfObj>,
        data: Vec<u8>,
        path: &Path,
    ) -> Result<Vec<u8>> {
        let filters: Vec<PdfObj> = match dict.get(b"Filter".as_slice()) {
            None => Vec::new(),
            Some(PdfObj::Name(_)) => vec![dict[b"Filter".as_slice()].clone()],
            Some(PdfObj::Array(items)) => items.clone(),
            Some(other) => {
                bail!("{path:?} has a stream with a malformed /Filter: {other:?}")
            }
        };
        let parms: Vec<Option<BTreeMap<Vec<u8>, PdfObj>>> =
            match dict.get(b"DecodeParms".as_slice()) {
                None => vec![None; filters.len()],
                Some(PdfObj::Dict(d)) => {
                    let mut v = vec![None; filters.len()];
                    if !v.is_empty() {
                        v[0] = Some(d.clone());
                    }
                    v
                }
                Some(PdfObj::Array(items)) => {
                    let mut v = vec![None; filters.len()];
                    for (slot, item) in v.iter_mut().zip(items.iter()) {
                        if let PdfObj::Dict(d) = item {
                            *slot = Some(d.clone());
                        }
                    }
                    v
                }
                _ => vec![None; filters.len()],
            };
        let mut bytes = data;
        for (filter, parm) in filters.iter().zip(parms.iter()) {
            let PdfObj::Name(name) = filter else {
                bail!("{path:?} has a stream with a malformed /Filter entry")
            };
            bytes = match name.as_slice() {
                b"ASCIIHexDecode" => Self::ascii_hex_decode(&bytes, path)?,
                b"ASCII85Decode" => Self::ascii85_decode(&bytes, path)?,
                b"FlateDecode" => Self::flate_decode(&bytes, parm.as_ref(), path)?,
                b"RunLengthDecode" => Self::run_length_decode(&bytes, path)?,
                b"LZWDecode" => Self::lzw_decode(&bytes, parm.as_ref(), path)?,
                b"DCTDecode" | b"CCITTFaxDecode" | b"JBIG2Decode" | b"JPXDecode" => {
                    bail!("{path:?} applies an image codec outside a content stream context")
                }
                b"Crypt" => bail!("{path:?} has a per-stream Crypt filter - unsupported"),
                other => bail!(
                    "{path:?} uses an unknown stream filter: {}",
                    String::from_utf8_lossy(other)
                ),
            };
        }
        Ok(bytes)
    }

    /// LZWDecode (ISO 32000-1 7.4.4): variable-width codes packed
    /// most-significant-bit first, starting at 9 bits, with 256 = clear
    /// the table and 257 = end of data; the code width grows when the
    /// table reaches 511 entries (one entry early, `/EarlyChange` 1, the
    /// default) or 512 (`/EarlyChange` 0), up to 12 bits. A full table
    /// keeps decoding without adding entries until the next clear code.
    /// A stream cut short, or one with a code beyond the table, keeps
    /// everything decoded before the break (the same salvage the Flate
    /// decoder gives a truncated stream) and is an error only when
    /// nothing was decoded. `/Predictor` unfiltering applies afterwards,
    /// exactly as for Flate.
    fn lzw_decode(
        data: &[u8],
        parms: Option<&BTreeMap<Vec<u8>, PdfObj>>,
        path: &Path,
    ) -> Result<Vec<u8>> {
        const MAX_OUTPUT: usize = 1 << 30;
        let early: usize = match parms
            .and_then(|p| p.get(b"EarlyChange".as_slice()))
            .and_then(PdfObj::as_int)
        {
            Some(0) => 0,
            _ => 1,
        };
        // Each table entry is (previous code, last byte); a string is
        // read back by walking the chain, then reversed.
        let mut prefix = [0u16; 4096];
        let mut suffix = [0u8; 4096];
        let mut out: Vec<u8> = Vec::new();
        let mut next: usize = 258;
        let mut width: u32 = 9;
        let mut prev: Option<usize> = None;
        let (mut acc, mut nbits) = (0u32, 0u32);
        let mut pos = 0usize;
        let mut chain: Vec<u8> = Vec::new();
        let mut failure: Option<&'static str> = None;
        'codes: loop {
            while nbits < width {
                let Some(&b) = data.get(pos) else {
                    break 'codes;
                };
                pos += 1;
                acc = (acc << 8) | u32::from(b);
                nbits += 8;
            }
            let code = ((acc >> (nbits - width)) & ((1 << width) - 1)) as usize;
            nbits -= width;
            acc &= (1u32 << nbits) - 1;
            if code == 256 {
                next = 258;
                width = 9;
                prev = None;
                continue;
            }
            if code == 257 {
                break;
            }
            let Some(p) = prev else {
                if code > 255 {
                    failure = Some("starts with a code that isn't a literal");
                    break;
                };
                out.push(code as u8);
                prev = Some(code);
                continue;
            };
            // The string for `code`: a table entry, or - for the one
            // code not yet in the table - the previous string plus its
            // own first byte.
            chain.clear();
            let mut cur = if code < next {
                code
            } else if code == next && next < 4096 {
                p
            } else {
                failure = Some("uses a code beyond its table");
                break;
            };
            while cur >= 258 {
                chain.push(suffix[cur]);
                cur = usize::from(prefix[cur]);
            }
            chain.push(cur as u8);
            chain.reverse();
            let entry_first = chain[0];
            if code == next {
                chain.push(entry_first);
            }
            if out.len() + chain.len() > MAX_OUTPUT {
                failure = Some("decodes to an unreasonable size");
                break;
            }
            out.extend_from_slice(&chain);
            if next < 4096 {
                prefix[next] = p as u16;
                suffix[next] = chain[0];
                next += 1;
                width = match next + early {
                    0..=511 => 9,
                    512..=1023 => 10,
                    1024..=2047 => 11,
                    _ => 12,
                };
            }
            prev = Some(code);
        }
        if let Some(why) = failure
            && out.is_empty()
        {
            bail!("{path:?} has an LZWDecode stream that {why}");
        }
        Self::finish_flate_decode(out, parms, path)
    }

    /// ASCIIHexDecode: hex pairs, whitespace ignored, terminated by
    /// `>`. An odd trailing nibble pads with zero, per the spec.
    fn ascii_hex_decode(data: &[u8], path: &Path) -> Result<Vec<u8>> {
        let end = data
            .iter()
            .position(|&b| b == b'>')
            .ok_or_else(|| anyhow!("{path:?} has an unterminated ASCIIHex stream"))?;
        let mut out = Vec::with_capacity(end / 2);
        let mut high: Option<u8> = None;
        for &b in &data[..end] {
            if b.is_ascii_whitespace() {
                continue;
            }
            let digit = (b as char)
                .to_digit(16)
                .ok_or_else(|| anyhow!("{path:?} has a non-hex digit in an ASCIIHex stream"))?
                as u8;
            match high.take() {
                None => high = Some(digit),
                Some(h) => out.push(h << 4 | digit),
            }
        }
        if let Some(h) = high {
            out.push(h << 4);
        }
        Ok(out)
    }

    /// ASCII85Decode (Adobe variant): `z` is four zero bytes,
    /// whitespace ignored, `~>` ends the data (anything after it is
    /// not decoded), and a final short group of k>1 characters yields
    /// k-1 bytes. A lone trailing character is malformed, not
    /// silently dropped.
    fn ascii85_decode(data: &[u8], path: &Path) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(data.len());
        let mut group: u64 = 0;
        let mut count = 0u8;
        let mut chars = data.iter().peekable();
        while let Some(&b) = chars.next() {
            if b.is_ascii_whitespace() {
                continue;
            }
            if b == b'z' {
                if count != 0 {
                    bail!("{path:?} has a misplaced `z` in an ASCII85 stream");
                }
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // `~>` is the end-of-data marker (the `~` never appears
            // otherwise - it is outside the `!`..`u` alphabet). Real
            // writers terminate nearly every ASCII85 stream with it;
            // without this arm the first such file failed here, not on
            // any synthetic fixture.
            if b == b'~' {
                if chars.next() != Some(&b'>') {
                    bail!("{path:?} has a malformed end-of-data marker in an ASCII85 stream");
                }
                break;
            }
            if !(b'!'..=b'u').contains(&b) {
                bail!("{path:?} has an invalid byte in an ASCII85 stream");
            }
            group = group * 85 + u64::from(b - b'!');
            count += 1;
            if count == 5 {
                for i in 0..4 {
                    out.push((group >> (24 - 8 * i)) as u8);
                }
                group = 0;
                count = 0;
            }
        }
        if count == 1 {
            bail!("{path:?} has a truncated final group in an ASCII85 stream");
        }
        if count > 1 {
            for _ in count..5 {
                group = group * 85 + 84;
            }
            for i in 0..count - 1 {
                out.push((group >> (24 - 8 * u64::from(i))) as u8);
            }
        }
        Ok(out)
    }

    /// FlateDecode: zlib-framed DEFLATE (header verified, Adler-32
    /// trailer verified against the decompressed bytes - both via the
    /// same primitives the gzip reader already trusts), falling back
    /// to raw DEFLATE only when the bytes carry no valid zlib header
    /// at all. That fallback is deliberate leniency, not sloppiness:
    /// a handful of real writers emit raw deflate despite the spec
    /// requiring the wrapper, and inflating either shape either
    /// succeeds byte-exactly or errors - there is no silent third
    /// outcome. `/Predictor` (PNG/TIFF unfiltering) applies on top
    /// when declared.
    /// Runs the shared `inflate_to` decode loop, but never discards
    /// whatever was already decoded when it fails partway through - a
    /// real, truncated-mid-stream PDF (a genuinely common corpus
    /// shape: an interrupted download, a tool that wrote the header
    /// before crashing) still has every complete DEFLATE block before
    /// the cut point fully valid and worth keeping. `Ok` carries the
    /// complete output; `Err` carries whatever prefix was decoded
    /// before the real error, alongside that error for the caller to
    /// report if the prefix turns out to be empty too.
    fn inflate_salvaging<R: std::io::Read>(
        input: R,
    ) -> std::result::Result<Vec<u8>, (Vec<u8>, Error)> {
        let mut out = Vec::new();
        match inflate_to(input, &mut out) {
            Ok(()) => Ok(out),
            Err(e) => Err((out, e)),
        }
    }

    fn flate_decode(
        data: &[u8],
        parms: Option<&BTreeMap<Vec<u8>, PdfObj>>,
        path: &Path,
    ) -> Result<Vec<u8>> {
        // A zero-length stream holds no data (a blank page's content,
        // as pikepdf and other writers emit it) - nothing to inflate.
        if data.iter().all(u8::is_ascii_whitespace) {
            return Ok(Vec::new());
        }
        let framed = Self::zlib_framed(data).is_some();
        let inflated = if framed {
            // The Adler trailer sits where the DEFLATE stream *ends*,
            // not unconditionally at the last 4 input bytes: real
            // writers leave stray trailing bytes (a one-byte NUL pad
            // from ASCII85-group rounding was the first case found),
            // and cutting the trailer at input end mis-verifies those
            // files. `BitReader` never over-reads past the final
            // block (single-byte reads, leftovers under a byte), so
            // the cursor position after `inflate` is exactly the next
            // byte boundary - the trailer's real home.
            let body = &data[2..];
            let mut cursor = std::io::Cursor::new(body);
            let inflated = match Self::inflate_salvaging(&mut cursor) {
                Ok(v) => v,
                Err((partial, _)) if !partial.is_empty() => {
                    // A real DEFLATE error partway through (a bad
                    // Huffman code, a truncated final block) - salvage
                    // the valid prefix rather than losing the whole
                    // page's text over it. No trailer to check against
                    // a stream that never finished decoding.
                    return Self::finish_flate_decode(partial, parms, path);
                }
                Err((_, e)) => {
                    return Err(e)
                        .with_context(|| format!("{path:?} has a corrupt FlateDecode stream"));
                }
            };
            let pos = cursor.position() as usize;
            // A missing trailer (`None`) means the stream decoded
            // completely - every DEFLATE block ended cleanly - but the
            // file was cut before the trailing 4-byte Adler-32
            // checksum: a truncated download/write, not a corrupt
            // decode. The content itself is already known-valid;
            // there's simply nothing left to verify it against, so
            // it's trusted rather than discarded over a missing
            // checksum.
            if let Some(trailer) = body.get(pos..pos + 4) {
                let expected = u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
                if Self::adler32(&inflated) != expected {
                    bail!("{path:?} has a FlateDecode stream with a bad checksum");
                }
            }
            inflated
        } else {
            let raw = Self::zlib_framed(data).unwrap_or(data);
            match Self::inflate_salvaging(std::io::Cursor::new(raw)) {
                Ok(v) => v,
                Err((partial, _)) if !partial.is_empty() => {
                    return Self::finish_flate_decode(partial, parms, path);
                }
                Err((_, e)) => {
                    return Err(e)
                        .with_context(|| format!("{path:?} has a corrupt FlateDecode stream"));
                }
            }
        };
        Self::finish_flate_decode(inflated, parms, path)
    }

    /// The tail every `flate_decode` outcome shares - fully decoded or
    /// a salvaged partial prefix alike - applying `/Predictor`
    /// unfiltering when the stream's own `/DecodeParms` declare one.
    fn finish_flate_decode(
        mut inflated: Vec<u8>,
        parms: Option<&BTreeMap<Vec<u8>, PdfObj>>,
        path: &Path,
    ) -> Result<Vec<u8>> {
        if let Some(predictor) = parms
            .and_then(|p| p.get(b"Predictor".as_slice()))
            .and_then(PdfObj::as_int)
        {
            inflated = Self::apply_predictor(
                &inflated,
                predictor,
                parms
                    .and_then(|p| p.get(b"Columns".as_slice()))
                    .and_then(PdfObj::as_int),
                parms
                    .and_then(|p| p.get(b"Colors".as_slice()))
                    .and_then(PdfObj::as_int),
                parms
                    .and_then(|p| p.get(b"BitsPerComponent".as_slice()))
                    .and_then(PdfObj::as_int),
                path,
            )?;
        }
        Ok(inflated)
    }

    /// Splits zlib framing from raw DEFLATE: `Some(body)` when the
    /// two-byte header is a valid RFC 1950 header (CM 8, sane CINFO,
    /// correct FCHECK) and a 4-byte trailer exists, else `None` (the
    /// caller inflates the whole input as raw DEFLATE instead).
    fn zlib_framed(data: &[u8]) -> Option<&[u8]> {
        if data.len() < 6 {
            return None;
        }
        let (cmf, flg) = (data[0], data[1]);
        if cmf & 0x0F != 8 || (cmf >> 4) > 7 {
            return None;
        }
        if (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
            return None;
        }
        Some(&data[2..data.len() - 4])
    }

    /// Minimal Adler-32 over decompressed bytes (the zlib trailer
    /// check in `flate_decode` above). A deliberately local duplicate
    /// of the spss/zlib one rather than a cross-feature import:
    /// `pdf` and `spss` are independently togglable features that must
    /// never depend on each other (the same controlled duplication
    /// the two XML parsers already accept for the identical reason).
    fn adler32(data: &[u8]) -> u32 {
        const MOD_ADLER: u32 = 65521;
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + u32::from(byte)) % MOD_ADLER;
            b = (b + a) % MOD_ADLER;
        }
        (b << 16) | a
    }

    /// PNG/TIFF predictor unfiltering for Flate-decoded data carrying
    /// `/Predictor`: 1 (or absent) is a pass-through; 2 is TIFF
    /// horizontal differencing; 10-15 are PNG None/Sub/Up/Average/Paeth
    /// (10 = auto-detect per row via the leading filter byte, 11-15
    /// fix one). Rows are `Columns × Colors` bytes wide at 8 bits per
    /// component (the only width implemented - anything else is a
    /// clean error, since sub-byte sample packing is a different
    /// decoder, not a parameter tweak). `/Columns` and `/Colors`
    /// default to 1 per the spec when absent.
    fn apply_predictor(
        data: &[u8],
        predictor: i64,
        columns: Option<i64>,
        colors: Option<i64>,
        bits: Option<i64>,
        path: &Path,
    ) -> Result<Vec<u8>> {
        if predictor == 1 {
            return Ok(data.to_vec());
        }
        let bits = bits.unwrap_or(8);
        if bits != 8 {
            bail!("{path:?} uses an unsupported predictor bit depth");
        }
        let columns = columns.unwrap_or(1).max(1) as usize;
        let colors = colors.unwrap_or(1).max(1) as usize;
        let stride = columns.saturating_mul(colors);
        if stride == 0 || stride > 1024 * 1024 {
            bail!("{path:?} has an impossible predictor row width");
        }
        if predictor == 2 {
            // TIFF horizontal differencing: each byte adds the byte
            // `colors` positions behind it (the same component of the
            // previous pixel), starting a row from zero.
            let mut out = Vec::with_capacity(data.len());
            for (i, &b) in data.iter().enumerate() {
                let left = if i % stride < colors {
                    0
                } else {
                    out[i - colors]
                };
                out.push(b.wrapping_add(left));
            }
            return Ok(out);
        }
        if !(10..=15).contains(&predictor) {
            bail!("{path:?} uses an unsupported predictor");
        }
        let fixed = if predictor > 10 {
            Some((predictor - 10) as u8)
        } else {
            None
        };
        let row_len = stride + 1;
        if !data.len().is_multiple_of(row_len) {
            bail!("{path:?} has predictor data that is not a whole number of rows");
        }
        let mut out = Vec::with_capacity(data.len() - data.len() / row_len);
        let mut prev = vec![0u8; stride];
        for row in data.chunks_exact(row_len) {
            let kind = fixed.unwrap_or(row[0]);
            if kind > 4 {
                bail!("{path:?} has an unknown PNG predictor row type");
            }
            let mut cur = vec![0u8; stride];
            for i in 0..stride {
                let (left, up, up_left) = (
                    if i >= colors { cur[i - colors] } else { 0 },
                    prev[i],
                    if i >= colors { prev[i - colors] } else { 0 },
                );
                let predicted = match kind {
                    0 => 0,
                    1 => left,
                    2 => up,
                    3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                    _ => {
                        let p = i64::from(left) + i64::from(up) - i64::from(up_left);
                        let (pa, pb, pc) = (
                            (p - i64::from(left)).abs(),
                            (p - i64::from(up)).abs(),
                            (p - i64::from(up_left)).abs(),
                        );
                        if pa <= pb && pa <= pc {
                            left
                        } else if pb <= pc {
                            up
                        } else {
                            up_left
                        }
                    }
                };
                cur[i] = row[i + 1].wrapping_add(predicted);
            }
            out.extend_from_slice(&cur);
            prev = cur;
        }
        Ok(out)
    }

    /// RunLengthDecode: `<128` starts a literal run, `>128` repeats
    /// the next byte, `128` ends the data. Truncation (a length that
    /// overruns the input) is a clean error, not a short read.
    fn run_length_decode(data: &[u8], path: &Path) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < data.len() {
            let len = data[i];
            i += 1;
            if len == 128 {
                break;
            } else if len < 128 {
                let run = len as usize + 1;
                let bytes = data
                    .get(i..i + run)
                    .ok_or_else(|| anyhow!("{path:?} has a truncated RunLength stream"))?;
                out.extend_from_slice(bytes);
                i += run;
            } else {
                let byte = *data
                    .get(i)
                    .ok_or_else(|| anyhow!("{path:?} has a truncated RunLength stream"))?;
                i += 1;
                out.extend(std::iter::repeat_n(byte, 257 - len as usize));
            }
        }
        Ok(out)
    }
}

/// WinAnsiEncoding (cp1252) byte-to-char. `0x00-0x7F` is ASCII and
/// `0xA0-0xFF` is Latin-1 identity (both fall through to `byte as
/// char`); only the `0x80-0x9F` window needs a real table, and its
/// five undefined positions map to U+FFFD rather than a guessed
/// letter. Every entry below was verified byte-for-byte against
/// `iconv -f WINDOWS-1252` on this machine before being trusted.
fn winansi_decode(byte: u8) -> char {
    match byte {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0x81 | 0x8D | 0x8F | 0x90 | 0x9D => '\u{FFFD}',
        _ => byte as char,
    }
}

/// MacRomanEncoding upper half (`0x80-0xFF`; the low half is ASCII
/// identity like every other encoding here). Transcribed, then
/// verified byte-for-byte against `iconv -f MACROMAN` - which caught
/// one real error before it shipped (`0xDB` is U+20AC, not U+00A4).
const MAC_ROMAN_HIGH: [u32; 128] = [
    0x00C4, 0x00C5, 0x00C7, 0x00C9, 0x00D1, 0x00D6, 0x00DC, 0x00E1, 0x00E0, 0x00E2, 0x00E4, 0x00E3,
    0x00E5, 0x00E7, 0x00E9, 0x00E8, 0x00EA, 0x00EB, 0x00ED, 0x00EC, 0x00EE, 0x00EF, 0x00F1, 0x00F3,
    0x00F2, 0x00F4, 0x00F6, 0x00F5, 0x00FA, 0x00F9, 0x00FB, 0x00FC, 0x2020, 0x00B0, 0x00A2, 0x00A3,
    0x00A7, 0x2022, 0x00B6, 0x00DF, 0x00AE, 0x00A9, 0x2122, 0x00B4, 0x00A8, 0x2260, 0x00C6, 0x00D8,
    0x221E, 0x00B1, 0x2264, 0x2265, 0x00A5, 0x00B5, 0x2202, 0x2211, 0x220F, 0x03C0, 0x222B, 0x00AA,
    0x00BA, 0x03A9, 0x00E6, 0x00F8, 0x00BF, 0x00A1, 0x00AC, 0x221A, 0x0192, 0x2248, 0x2206, 0x00AB,
    0x00BB, 0x2026, 0x00A0, 0x00C0, 0x00C3, 0x00D5, 0x0152, 0x0153, 0x2013, 0x2014, 0x201C, 0x201D,
    0x2018, 0x2019, 0x00F7, 0x25CA, 0x00FF, 0x0178, 0x2044, 0x20AC, 0x2039, 0x203A, 0xFB01, 0xFB02,
    0x2021, 0x00B7, 0x201A, 0x201E, 0x2030, 0x00C2, 0x00CA, 0x00C1, 0x00CB, 0x00C8, 0x00CD, 0x00CE,
    0x00CF, 0x00CC, 0x00D3, 0x00D4, 0xF8FF, 0x00D2, 0x00DA, 0x00DB, 0x00D9, 0x0131, 0x02C6, 0x02DC,
    0x00AF, 0x02D8, 0x02D9, 0x02DA, 0x00B8, 0x02DD, 0x02DB, 0x02C7,
];

fn macroman_decode(byte: u8) -> char {
    if byte < 0x80 {
        byte as char
    } else {
        char::from_u32(MAC_ROMAN_HIGH[(byte - 0x80) as usize]).unwrap_or('\u{FFFD}')
    }
}

/// Adobe StandardEncoding (PDF 32000-1 Annex D.2) - a real font's
    /// own PostScript built-in encoding for a nonsymbolic Type1 program
    /// with no `/Encoding` entry at all in its PDF font dictionary,
    /// PDF's own documented fallback (9.6.6.2) rather than a guess: a
    /// real, embedded LaTeX/dvips font sampled from this project's own
    /// corpus sweep for this feature (Computer Modern Roman/Italic)
    /// declares `/Encoding StandardEncoding def` explicitly in its own
    /// (unencrypted) Type1 header, confirmed by actually decompressing
    /// and reading one before trusting this table applies at all - not
    /// assumed from the spec's own fallback rule alone. Every glyph name
    /// below (and its Unicode resolution, via the existing
    /// `glyph_to_string` this project's `/Differences`-array decode
    /// already trusts) was cross-checked against `pdfminer`'s own
    /// independent `encodingdb.ENCODING` table - a real, separate
    /// implementation's own StandardEncoding data, not transcribed from
    /// memory the way this project's own history once declined to (see
    /// the design philosophy section's own "no fixture, no trust"
    /// reasoning this closes). Unmapped codes (`None`) - mostly the
    /// C0/C1 control ranges and a handful of positions StandardEncoding
    /// itself never assigns - decode to U+FFFD via `fill_standard_table`'s
    /// own fallback, the same as every other base table here.
    #[rustfmt::skip]
    const STANDARD_ENCODING: [Option<&'static [u8]>; 256] = [
        None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None,
        Some(b"space"), Some(b"exclam"), Some(b"quotedbl"), Some(b"numbersign"),
        Some(b"dollar"), Some(b"percent"), Some(b"ampersand"), Some(b"quoteright"),
        Some(b"parenleft"), Some(b"parenright"), Some(b"asterisk"), Some(b"plus"),
        Some(b"comma"), Some(b"hyphen"), Some(b"period"), Some(b"slash"),
        Some(b"zero"), Some(b"one"), Some(b"two"), Some(b"three"),
        Some(b"four"), Some(b"five"), Some(b"six"), Some(b"seven"),
        Some(b"eight"), Some(b"nine"), Some(b"colon"), Some(b"semicolon"),
        Some(b"less"), Some(b"equal"), Some(b"greater"), Some(b"question"),
        Some(b"at"), Some(b"A"), Some(b"B"), Some(b"C"),
        Some(b"D"), Some(b"E"), Some(b"F"), Some(b"G"),
        Some(b"H"), Some(b"I"), Some(b"J"), Some(b"K"),
        Some(b"L"), Some(b"M"), Some(b"N"), Some(b"O"),
        Some(b"P"), Some(b"Q"), Some(b"R"), Some(b"S"),
        Some(b"T"), Some(b"U"), Some(b"V"), Some(b"W"),
        Some(b"X"), Some(b"Y"), Some(b"Z"), Some(b"bracketleft"),
        Some(b"backslash"), Some(b"bracketright"), Some(b"asciicircum"), Some(b"underscore"),
        Some(b"quoteleft"), Some(b"a"), Some(b"b"), Some(b"c"),
        Some(b"d"), Some(b"e"), Some(b"f"), Some(b"g"),
        Some(b"h"), Some(b"i"), Some(b"j"), Some(b"k"),
        Some(b"l"), Some(b"m"), Some(b"n"), Some(b"o"),
        Some(b"p"), Some(b"q"), Some(b"r"), Some(b"s"),
        Some(b"t"), Some(b"u"), Some(b"v"), Some(b"w"),
        Some(b"x"), Some(b"y"), Some(b"z"), Some(b"braceleft"),
        Some(b"bar"), Some(b"braceright"), Some(b"asciitilde"), None,
        None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None,
        None, Some(b"exclamdown"), Some(b"cent"), Some(b"sterling"),
        Some(b"fraction"), Some(b"yen"), Some(b"florin"), Some(b"section"),
        Some(b"currency"), Some(b"quotesingle"), Some(b"quotedblleft"), Some(b"guillemotleft"),
        Some(b"guilsinglleft"), Some(b"guilsinglright"), Some(b"fi"), Some(b"fl"),
        None, Some(b"endash"), Some(b"dagger"), Some(b"daggerdbl"),
        Some(b"periodcentered"), None, Some(b"paragraph"), Some(b"bullet"),
        Some(b"quotesinglbase"), Some(b"quotedblbase"), Some(b"quotedblright"), Some(b"guillemotright"),
        Some(b"ellipsis"), Some(b"perthousand"), None, Some(b"questiondown"),
        None, Some(b"grave"), Some(b"acute"), Some(b"circumflex"),
        Some(b"tilde"), Some(b"macron"), Some(b"breve"), Some(b"dotaccent"),
        Some(b"dieresis"), None, Some(b"ring"), Some(b"cedilla"),
        None, Some(b"hungarumlaut"), Some(b"ogonek"), Some(b"caron"),
        Some(b"emdash"), None, None, None,
        None, None, None, None,
        None, None, None, None,
        None, None, None, None,
        None, Some(b"AE"), None, Some(b"ordfeminine"),
        None, None, None, None,
        Some(b"Lslash"), Some(b"Oslash"), Some(b"OE"), Some(b"ordmasculine"),
        None, None, None, None,
        None, Some(b"ae"), None, None,
        None, Some(b"dotlessi"), None, None,
        Some(b"lslash"), Some(b"oslash"), Some(b"oe"), Some(b"germandbls"),
        None, None, None, None,
    ];

/// Adobe's CFF standard strings (Technical Note #5176, Appendix A):
    /// the 391 glyph and metadata names a CFF font refers to by string ID
    /// (SID) 0-390 without storing them itself. Generated from fontTools'
    /// own `cffStandardStrings` (an independent, widely used CFF
    /// implementation), not typed from memory.
    #[rustfmt::skip]
    const CFF_STANDARD_STRINGS: [&[u8]; 391] = [
        b".notdef", b"space", b"exclam", b"quotedbl", b"numbersign", b"dollar", b"percent",
        b"ampersand", b"quoteright", b"parenleft", b"parenright", b"asterisk", b"plus",
        b"comma", b"hyphen", b"period", b"slash", b"zero", b"one", b"two", b"three",
        b"four", b"five", b"six", b"seven", b"eight", b"nine", b"colon", b"semicolon",
        b"less", b"equal", b"greater", b"question", b"at", b"A", b"B", b"C", b"D", b"E",
        b"F", b"G", b"H", b"I", b"J", b"K", b"L", b"M", b"N", b"O", b"P", b"Q", b"R", b"S",
        b"T", b"U", b"V", b"W", b"X", b"Y", b"Z", b"bracketleft", b"backslash",
        b"bracketright", b"asciicircum", b"underscore", b"quoteleft", b"a", b"b", b"c",
        b"d", b"e", b"f", b"g", b"h", b"i", b"j", b"k", b"l", b"m", b"n", b"o", b"p", b"q",
        b"r", b"s", b"t", b"u", b"v", b"w", b"x", b"y", b"z", b"braceleft", b"bar",
        b"braceright", b"asciitilde", b"exclamdown", b"cent", b"sterling", b"fraction",
        b"yen", b"florin", b"section", b"currency", b"quotesingle", b"quotedblleft",
        b"guillemotleft", b"guilsinglleft", b"guilsinglright", b"fi", b"fl", b"endash",
        b"dagger", b"daggerdbl", b"periodcentered", b"paragraph", b"bullet",
        b"quotesinglbase", b"quotedblbase", b"quotedblright", b"guillemotright",
        b"ellipsis", b"perthousand", b"questiondown", b"grave", b"acute", b"circumflex",
        b"tilde", b"macron", b"breve", b"dotaccent", b"dieresis", b"ring", b"cedilla",
        b"hungarumlaut", b"ogonek", b"caron", b"emdash", b"AE", b"ordfeminine", b"Lslash",
        b"Oslash", b"OE", b"ordmasculine", b"ae", b"dotlessi", b"lslash", b"oslash", b"oe",
        b"germandbls", b"onesuperior", b"logicalnot", b"mu", b"trademark", b"Eth",
        b"onehalf", b"plusminus", b"Thorn", b"onequarter", b"divide", b"brokenbar",
        b"degree", b"thorn", b"threequarters", b"twosuperior", b"registered", b"minus",
        b"eth", b"multiply", b"threesuperior", b"copyright", b"Aacute", b"Acircumflex",
        b"Adieresis", b"Agrave", b"Aring", b"Atilde", b"Ccedilla", b"Eacute",
        b"Ecircumflex", b"Edieresis", b"Egrave", b"Iacute", b"Icircumflex", b"Idieresis",
        b"Igrave", b"Ntilde", b"Oacute", b"Ocircumflex", b"Odieresis", b"Ograve",
        b"Otilde", b"Scaron", b"Uacute", b"Ucircumflex", b"Udieresis", b"Ugrave",
        b"Yacute", b"Ydieresis", b"Zcaron", b"aacute", b"acircumflex", b"adieresis",
        b"agrave", b"aring", b"atilde", b"ccedilla", b"eacute", b"ecircumflex",
        b"edieresis", b"egrave", b"iacute", b"icircumflex", b"idieresis", b"igrave",
        b"ntilde", b"oacute", b"ocircumflex", b"odieresis", b"ograve", b"otilde",
        b"scaron", b"uacute", b"ucircumflex", b"udieresis", b"ugrave", b"yacute",
        b"ydieresis", b"zcaron", b"exclamsmall", b"Hungarumlautsmall", b"dollaroldstyle",
        b"dollarsuperior", b"ampersandsmall", b"Acutesmall", b"parenleftsuperior",
        b"parenrightsuperior", b"twodotenleader", b"onedotenleader", b"zerooldstyle",
        b"oneoldstyle", b"twooldstyle", b"threeoldstyle", b"fouroldstyle", b"fiveoldstyle",
        b"sixoldstyle", b"sevenoldstyle", b"eightoldstyle", b"nineoldstyle",
        b"commasuperior", b"threequartersemdash", b"periodsuperior", b"questionsmall",
        b"asuperior", b"bsuperior", b"centsuperior", b"dsuperior", b"esuperior",
        b"isuperior", b"lsuperior", b"msuperior", b"nsuperior", b"osuperior", b"rsuperior",
        b"ssuperior", b"tsuperior", b"ff", b"ffi", b"ffl", b"parenleftinferior",
        b"parenrightinferior", b"Circumflexsmall", b"hyphensuperior", b"Gravesmall",
        b"Asmall", b"Bsmall", b"Csmall", b"Dsmall", b"Esmall", b"Fsmall", b"Gsmall",
        b"Hsmall", b"Ismall", b"Jsmall", b"Ksmall", b"Lsmall", b"Msmall", b"Nsmall",
        b"Osmall", b"Psmall", b"Qsmall", b"Rsmall", b"Ssmall", b"Tsmall", b"Usmall",
        b"Vsmall", b"Wsmall", b"Xsmall", b"Ysmall", b"Zsmall", b"colonmonetary",
        b"onefitted", b"rupiah", b"Tildesmall", b"exclamdownsmall", b"centoldstyle",
        b"Lslashsmall", b"Scaronsmall", b"Zcaronsmall", b"Dieresissmall", b"Brevesmall",
        b"Caronsmall", b"Dotaccentsmall", b"Macronsmall", b"figuredash", b"hypheninferior",
        b"Ogoneksmall", b"Ringsmall", b"Cedillasmall", b"questiondownsmall", b"oneeighth",
        b"threeeighths", b"fiveeighths", b"seveneighths", b"onethird", b"twothirds",
        b"zerosuperior", b"foursuperior", b"fivesuperior", b"sixsuperior",
        b"sevensuperior", b"eightsuperior", b"ninesuperior", b"zeroinferior",
        b"oneinferior", b"twoinferior", b"threeinferior", b"fourinferior", b"fiveinferior",
        b"sixinferior", b"seveninferior", b"eightinferior", b"nineinferior",
        b"centinferior", b"dollarinferior", b"periodinferior", b"commainferior",
        b"Agravesmall", b"Aacutesmall", b"Acircumflexsmall", b"Atildesmall",
        b"Adieresissmall", b"Aringsmall", b"AEsmall", b"Ccedillasmall", b"Egravesmall",
        b"Eacutesmall", b"Ecircumflexsmall", b"Edieresissmall", b"Igravesmall",
        b"Iacutesmall", b"Icircumflexsmall", b"Idieresissmall", b"Ethsmall",
        b"Ntildesmall", b"Ogravesmall", b"Oacutesmall", b"Ocircumflexsmall",
        b"Otildesmall", b"Odieresissmall", b"OEsmall", b"Oslashsmall", b"Ugravesmall",
        b"Uacutesmall", b"Ucircumflexsmall", b"Udieresissmall", b"Yacutesmall",
        b"Thornsmall", b"Ydieresissmall", b"001.000", b"001.001", b"001.002", b"001.003",
        b"Black", b"Bold", b"Book", b"Light", b"Medium", b"Regular", b"Roman", b"Semibold",
    ];

/// `uni2010` / `u2010` glyph names: literal Unicode codepoints, the
/// convention subsetted fonts use instead of AGL names (`uni` + 4 hex
/// digits, or `u` + 4-6 hex). Surrogates and out-of-range values are
/// `None` - an unknown glyph error, not a replacement char smuggled
/// through a code path that promises exactness.
fn uni_name_to_char(name: &[u8]) -> Option<char> {
    let hex = if let Some(h) = name.strip_prefix(b"uni") {
        if h.len() != 4 {
            return None;
        }
        h
    } else {
        let h = name.strip_prefix(b"u")?;
        if !(4..=6).contains(&h.len()) {
            return None;
        }
        h
    };
    if !hex.iter().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let s = std::str::from_utf8(hex).ok()?;
    char::from_u32(u32::from_str_radix(s, 16).ok()?)
}

/// Adobe Glyph List subset: glyph names a `/Differences` array can
/// plausibly carry, to Unicode. Single letters/digits are the byte
/// itself (handled by the caller, not here); anything unlisted is
/// `None` here, and `glyph_component` falls through to the generated
/// tables. Greek is included (Symbol-flavored Differences without
/// ToUnicode are rare but real). A name nothing resolves reads as
/// U+FFFD, never a guessed glyph.
fn agl_lookup(name: &[u8]) -> Option<char> {
    Some(match name {
        b"space" => ' ',
        b"nobreakspace" => '\u{00A0}',
        b"hyphen" => '-',
        b"endash" => '\u{2013}',
        b"emdash" => '\u{2014}',
        b"quoteleft" => '\u{2018}',
        b"quoteright" => '\u{2019}',
        b"quotesinglbase" => '\u{201A}',
        b"quotedblleft" => '\u{201C}',
        b"quotedblright" => '\u{201D}',
        b"quotedblbase" => '\u{201E}',
        b"quotesingle" => '\'',
        b"quotedbl" => '"',
        b"grave" => '`',
        b"acute" => '\u{00B4}',
        b"bullet" => '\u{2022}',
        b"ellipsis" => '\u{2026}',
        b"dagger" => '\u{2020}',
        b"daggerdbl" => '\u{2021}',
        b"section" => '\u{00A7}',
        b"paragraph" => '\u{00B6}',
        b"copyright" => '\u{00A9}',
        b"registered" => '\u{00AE}',
        b"trademark" => '\u{2122}',
        b"degree" => '\u{00B0}',
        b"perthousand" => '\u{2030}',
        b"Euro" => '\u{20AC}',
        b"florin" => '\u{0192}',
        b"guilsinglleft" => '\u{2039}',
        b"guilsinglright" => '\u{203A}',
        b"guillemotleft" => '\u{00AB}',
        b"guillemotright" => '\u{00BB}',
        b"fi" => '\u{FB01}',
        b"fl" => '\u{FB02}',
        b"ff" => '\u{FB00}',
        b"ffi" => '\u{FB03}',
        b"ffl" => '\u{FB04}',
        // Underscore ligature variants: subsetted fonts commonly
        // rename the same glyphs `f_i`/`f_l`/...
        b"f_i" => '\u{FB01}',
        b"f_l" => '\u{FB02}',
        b"f_f" => '\u{FB00}',
        b"f_f_i" => '\u{FB03}',
        b"f_f_l" => '\u{FB04}',
        // `.notdef` is the undefined-glyph marker, not a real
        // character: U+FFFD is its honest equivalent, never a guess
        // at what the missing glyph should have been.
        b".notdef" => '\u{FFFD}',
        // Full ASCII punctuation + digits under their AGL names:
        // subsetted fonts address plain `,`/`.`/`@` as
        // `/comma`/period`/`at`, and the first real-file sweep
        // failed three separate fonts on exactly these.
        b"exclam" => '!',
        b"numbersign" => '#',
        b"dollar" => '$',
        b"percent" => '%',
        b"ampersand" => '&',
        b"parenleft" => '(',
        b"parenright" => ')',
        b"asterisk" => '*',
        b"plus" => '+',
        b"comma" => ',',
        b"period" => '.',
        b"slash" => '/',
        b"colon" => ':',
        b"semicolon" => ';',
        b"less" => '<',
        b"equal" => '=',
        b"greater" => '>',
        b"question" => '?',
        b"at" => '@',
        b"bracketleft" => '[',
        b"backslash" => '\\',
        b"bracketright" => ']',
        b"asciicircum" => '^',
        b"underscore" => '_',
        b"braceleft" => '{',
        b"bar" => '|',
        b"braceright" => '}',
        b"asciitilde" => '~',
        b"zero" => '0',
        b"one" => '1',
        b"two" => '2',
        b"three" => '3',
        b"four" => '4',
        b"five" => '5',
        b"six" => '6',
        b"seven" => '7',
        b"eight" => '8',
        b"nine" => '9',
        b"minus" => '\u{2212}',
        b"multiply" => '\u{00D7}',
        b"divide" => '\u{00F7}',
        b"plusminus" => '\u{00B1}',
        b"sterling" => '\u{00A3}',
        b"yen" => '\u{00A5}',
        b"onehalf" => '\u{00BD}',
        b"onequarter" => '\u{00BC}',
        b"threequarters" => '\u{00BE}',
        b"onesuperior" => '\u{00B9}',
        b"twosuperior" => '\u{00B2}',
        b"threesuperior" => '\u{00B3}',
        b"breve" => '\u{02D8}',
        b"caron" => '\u{02C7}',
        b"circumflex" => '\u{02C6}',
        b"dieresis" => '\u{00A8}',
        b"dotaccent" => '\u{02D9}',
        b"hungarumlaut" => '\u{02DD}',
        b"macron" => '\u{00AF}',
        b"ogonek" => '\u{02DB}',
        b"Eogonek" => '\u{0118}',
        b"eogonek" => '\u{0119}',
        b"ring" => '\u{02DA}',
        b"tilde" => '\u{02DC}',
        b"Ccirc" => '\u{0108}',
        b"ccirc" => '\u{0109}',
        b"Ccircumflex" => '\u{0108}',
        b"ccircumflex" => '\u{0109}',
        b"Gcirc" => '\u{011C}',
        b"gcirc" => '\u{011D}',
        b"Gcircumflex" => '\u{011C}',
        b"gcircumflex" => '\u{011D}',
        b"Hcirc" => '\u{0124}',
        b"hcirc" => '\u{0125}',
        b"Hcircumflex" => '\u{0124}',
        b"hcircumflex" => '\u{0125}',
        b"Jcirc" => '\u{0134}',
        b"jcirc" => '\u{0135}',
        b"Jcircumflex" => '\u{0134}',
        b"jcircumflex" => '\u{0135}',
        b"Scirc" => '\u{015C}',
        b"scirc" => '\u{015D}',
        b"Scircumflex" => '\u{015C}',
        b"scircumflex" => '\u{015D}',
        // Second wave: every one of these surfaced from real files
        // (French payslips, bank statements, Eastern European text)
        // after the first sweep refused their fonts. Same fixed,
        // checkable mappings as everything above - no guessing.
        b"periodcentered" => '\u{00B7}',
        b"cent" => '\u{00A2}',
        b"currency" => '\u{00A4}',
        b"brokenbar" => '\u{00A6}',
        b"logicalnot" => '\u{00AC}',
        b"sfthyphen" => '\u{00AD}',
        b"ordfeminine" => '\u{00AA}',
        b"ordmasculine" => '\u{00BA}',
        b"questiondown" => '\u{00BF}',
        b"exclamdown" => '\u{00A1}',
        b"infinity" => '\u{221E}',
        b"lessequal" => '\u{2264}',
        b"greaterequal" => '\u{2265}',
        b"notequal" => '\u{2260}',
        b"approxequal" => '\u{2248}',
        b"integral" => '\u{222B}',
        b"radical" => '\u{221A}',
        b"lozenge" => '\u{25CA}',
        b"arrowleft" => '\u{2190}',
        b"arrowright" => '\u{2192}',
        b"arrowup" => '\u{2191}',
        b"arrowdown" => '\u{2193}',
        b"arrowboth" => '\u{2194}',
        b"checkmark" => '\u{2713}',
        b"st" => '\u{FB06}',
        b"Germandbls" => '\u{1E9E}',
        b"zerooldstyle" => '0',
        b"oneoldstyle" => '1',
        b"twooldstyle" => '2',
        b"threeoldstyle" => '3',
        b"fouroldstyle" => '4',
        b"fiveoldstyle" => '5',
        b"sixoldstyle" => '6',
        b"sevenoldstyle" => '7',
        b"eightoldstyle" => '8',
        b"nineoldstyle" => '9',
        b"Lslash" => '\u{0141}',
        b"lslash" => '\u{0142}',
        b"Zacute" => '\u{0179}',
        b"zacute" => '\u{017A}',
        b"Sacute" => '\u{015A}',
        b"sacute" => '\u{015B}',
        b"Cacute" => '\u{0106}',
        b"cacute" => '\u{0107}',
        b"Ccaron" => '\u{010C}',
        b"ccaron" => '\u{010D}',
        b"Dcaron" => '\u{010E}',
        b"dcaron" => '\u{010F}',
        b"Tcaron" => '\u{0164}',
        b"tcaron" => '\u{0165}',
        b"Ecaron" => '\u{011A}',
        b"ecaron" => '\u{011B}',
        b"Racute" => '\u{0154}',
        b"racute" => '\u{0155}',
        b"Rcaron" => '\u{0158}',
        b"rcaron" => '\u{0159}',
        b"Nacute" => '\u{0143}',
        b"nacute" => '\u{0144}',
        b"Uring" => '\u{016E}',
        b"uring" => '\u{016F}',
        b"Abreve" => '\u{0102}',
        b"abreve" => '\u{0103}',
        b"Gbreve" => '\u{011E}',
        b"gbreve" => '\u{011F}',
        b"Idotaccent" => '\u{0130}',
        b"Scedilla" => '\u{015E}',
        b"scedilla" => '\u{015F}',
        b"Scommaaccent" => '\u{0218}',
        b"scommaaccent" => '\u{0219}',
        b"Tcommaaccent" => '\u{021A}',
        b"tcommaaccent" => '\u{021B}',
        b"IJ" => '\u{0132}',
        b"ij" => '\u{0133}',
        b"Eng" => '\u{014A}',
        b"eng" => '\u{014B}',
        // Third wave: math/technical names from the same sweep
        // (textbook PDF, bank forms). Same fixed-mapping discipline.
        b"summation" => '\u{2211}',
        b"product" => '\u{220F}',
        b"partialdiff" => '\u{2202}',
        b"gradient" => '\u{2207}',
        b"universal" => '\u{2200}',
        b"existential" => '\u{2203}',
        b"emptyset" => '\u{2205}',
        b"element" => '\u{2208}',
        b"owner" => '\u{220B}',
        b"angle" => '\u{2220}',
        b"perpendicular" => '\u{22A5}',
        b"therefore" => '\u{2234}',
        b"because" => '\u{2235}',
        b"similar" => '\u{223C}',
        b"congruent" => '\u{2245}',
        b"equivalence" => '\u{2261}',
        b"proportional" => '\u{221D}',
        b"aleph" => '\u{2135}',
        b"weierstrass" => '\u{2118}',
        b"Ohm" => '\u{2126}',
        b"ohm" => '\u{2126}',
        b"Angstrom" => '\u{212B}',
        b"increment" => '\u{2206}',
        b"coproduct" => '\u{2210}',
        b"union" => '\u{222A}',
        b"intersection" => '\u{2229}',
        b"logicaland" => '\u{2227}',
        b"logicalor" => '\u{2228}',
        b"openbullet" => '\u{25E6}',
        // The combining negation slash (U+0338): math fonts address
        // it as `negationslash` per the AGL, overlaid on a base
        // symbol rather than precomposed.
        b"Delta1" => '\u{0394}',
        b"Cdotaccent" => '\u{010A}',
        b"cdotaccent" => '\u{010B}',
        b"SI" => '\u{000F}',
        b"SO" => '\u{000E}',
        b"negationslash" => '\u{0338}',
        b"Omega1" => '\u{03A9}',
        b"bracketleftbig" => '[',
        b"bracketrightbig" => ']',
        b"parenleftbig" => '(',
        b"parenrightbig" => ')',
        b"parenleftBig" => '(',
        b"parenrightBig" => ')',
        b"bracketleftBig" => '[',
        b"bracketrightBig" => ']',
        b"braceleftBig" => '{',
        b"bracerightBig" => '}',
        b"Ebreve" => '\u{0114}',
        b"ebreve" => '\u{0115}',
        b"Edotaccent" => '\u{0116}',
        b"edotaccent" => '\u{0117}',
        // C0 controls + DEL under their standard names: custom
        // text encodings use them as filler slots (like DC1-DC4/SI
        // above) - honoring the declared name, not guessing content.
        b"NUL" => '\u{0000}',
        b"SOH" => '\u{0001}',
        b"STX" => '\u{0002}',
        b"ETX" => '\u{0003}',
        b"EOT" => '\u{0004}',
        b"ENQ" => '\u{0005}',
        b"ACK" => '\u{0006}',
        b"BEL" => '\u{0007}',
        b"BS" => '\u{0008}',
        b"HT" => '\u{0009}',
        b"LF" => '\u{000A}',
        b"VT" => '\u{000B}',
        b"FF" => '\u{000C}',
        b"CR" => '\u{000D}',
        b"DLE" => '\u{0010}',
        b"NAK" => '\u{0015}',
        b"SYN" => '\u{0016}',
        b"ETB" => '\u{0017}',
        b"CAN" => '\u{0018}',
        b"EM" => '\u{0019}',
        b"SUB" => '\u{001A}',
        b"ESC" => '\u{001B}',
        b"FS" => '\u{001C}',
        b"GS" => '\u{001D}',
        b"RS" => '\u{001E}',
        b"US" => '\u{001F}',
        b"DEL" => '\u{007F}',
        b"parenleftbigg" => '(',
        b"parenrightbigg" => ')',
        b"bracketleftbigg" => '[',
        b"bracketrightbigg" => ']',
        b"parenleftBigg" => '(',
        b"parenrightBigg" => ')',
        b"bracketleftBigg" => '[',
        b"bracketrightBigg" => ']',
        b"braceleftbig" => '{',
        b"bracerightbig" => '}',
        b"braceleftbigg" => '{',
        b"bracerightbigg" => '}',
        b"braceleftBigg" => '{',
        b"bracerightBigg" => '}',
        b"Aringa" => '\u{01FA}',
        b"aringa" => '\u{01FB}',
        b"Aringacute" => '\u{01FA}',
        b"aringacute" => '\u{01FB}',
        // TeX delimiter families (cmex-style big variants): angle,
        // floor, ceil, slash - each in big/Big/bigg/Bigg spellings,
        // all reading as their base character. Fragment pieces
        // (`parenlefttp`, `bracketrightbt`, ...) are deliberately
        // absent: a fragment is not its whole delimiter.
        b"angleleftbig" => '\u{2329}',
        b"anglerightbig" => '\u{232A}',
        b"angleleftBig" => '\u{2329}',
        b"anglerightBig" => '\u{232A}',
        b"angleleftbigg" => '\u{2329}',
        b"anglerightbigg" => '\u{232A}',
        b"angleleftBigg" => '\u{2329}',
        b"anglerightBigg" => '\u{232A}',
        b"floorleftbig" => '\u{230A}',
        b"floorrightbig" => '\u{230B}',
        b"floorleftBig" => '\u{230A}',
        b"floorrightBig" => '\u{230B}',
        b"floorleftbigg" => '\u{230A}',
        b"floorrightbigg" => '\u{230B}',
        b"floorleftBigg" => '\u{230A}',
        b"floorrightBigg" => '\u{230B}',
        b"ceilleftbig" => '\u{2308}',
        b"ceilrightbig" => '\u{2309}',
        b"ceilleftBig" => '\u{2308}',
        b"ceilrightBig" => '\u{2309}',
        b"ceilleftbigg" => '\u{2308}',
        b"ceilrightbigg" => '\u{2309}',
        b"ceilleftBigg" => '\u{2308}',
        b"ceilrightBigg" => '\u{2309}',
        b"slashbig" => '/',
        b"slashBig" => '/',
        b"slashbigg" => '/',
        b"slashBigg" => '/',
        b"backslashbig" => '\\',
        b"backslashBig" => '\\',
        b"backslashbigg" => '\\',
        b"backslashBigg" => '\\',
        // Computer Modern's cmex text/display-size and radical-size
        // variants of AGL math symbols (names observed in real cmex10
        // font programs' own encodings), mapped to the AGL value of
        // the base symbol - the same size-variant principle as the
        // big-delimiter family above.
        b"summationtext" => '\u{2211}',
        b"summationdisplay" => '\u{2211}',
        b"producttext" => '\u{220F}',
        b"productdisplay" => '\u{220F}',
        b"integraltext" => '\u{222B}',
        b"integraldisplay" => '\u{222B}',
        b"radicalbig" => '\u{221A}',
        b"radicalBig" => '\u{221A}',
        b"radicalbigg" => '\u{221A}',
        b"radicalBigg" => '\u{221A}',
        b"Aogonek" => '\u{0104}',
        b"aogonek" => '\u{0105}',
        b"Aogone" => '\u{0104}',
        b"aogone" => '\u{0105}',
        b"Sigma1" => '\u{03A3}',
        b"Amacron" => '\u{0100}',
        b"amacron" => '\u{0101}',
        b"Emacron" => '\u{0112}',
        b"emacron" => '\u{0113}',
        b"Imacron" => '\u{012A}',
        b"imacron" => '\u{012B}',
        b"Omacron" => '\u{014C}',
        b"omacron" => '\u{014D}',
        b"Umacron" => '\u{016A}',
        b"umacron" => '\u{016B}',
        b"Ymacron" => '\u{0232}',
        b"ymacron" => '\u{0233}',
        b"DC1" => '\u{0011}',
        b"DC2" => '\u{0012}',
        b"DC3" => '\u{0013}',
        b"DC4" => '\u{0014}',
        b"asteriskmath" => '\u{2217}',
        b"circleplus" => '\u{2295}',
        b"circlemultiply" => '\u{2297}',
        b"circledot" => '\u{2299}',
        b"spade" => '\u{2660}',
        b"club" => '\u{2663}',
        b"heart" => '\u{2665}',
        b"diamond" => '\u{2666}',
        b"scissors" => '\u{2702}',
        b"carriagereturn" => '\u{21B5}',
        b"arrowupdn" => '\u{2195}',
        b"arrowdblleft" => '\u{21D0}',
        b"arrowdblright" => '\u{21D2}',
        b"arrowdblboth" => '\u{21D4}',
        b"arrowdblup" => '\u{21D1}',
        b"arrowdbldown" => '\u{21D3}',
        b"angleleft" => '\u{2329}',
        b"angleright" => '\u{232A}',
        b"pilcrow" => '\u{00B6}',
        b"referencemark" => '\u{203B}',
        b"minute" => '\u{2032}',
        b"second" => '\u{2033}',
        b"prime" => '\u{2032}',
        b"quoteprime" => '\u{2032}',
        b"tripleprime" => '\u{2034}',
        b"figuredash" => '\u{2012}',
        b"fraction" => '\u{2044}',
        b"numero" => '\u{2116}',
        b"apple" => '\u{F8FF}',
        b"longs" => '\u{017F}',
        b"Lacute" => '\u{0139}',
        b"lacute" => '\u{013A}',
        b"Dcroat" => '\u{0110}',
        b"dcroat" => '\u{0111}',
        b"Gcommaaccent" => '\u{0122}',
        b"gcommaaccent" => '\u{0123}',
        b"Schwa" => '\u{018F}',
        b"schwa" => '\u{0259}',
        b"subset" => '\u{2282}',
        b"superset" => '\u{2283}',
        b"subseteq" => '\u{2286}',
        b"superseteq" => '\u{2287}',
        b"nbspace" => '\u{00A0}',
        b"Alphatonos" => '\u{0386}',
        b"Epsilontonos" => '\u{0388}',
        b"Etatonos" => '\u{0389}',
        b"Iotatonos" => '\u{038A}',
        b"Omicrontonos" => '\u{038C}',
        b"Upsilontonos" => '\u{038E}',
        b"Omegatonos" => '\u{038F}',
        b"alphatonos" => '\u{03AC}',
        b"epsilontonos" => '\u{03AD}',
        b"etatonos" => '\u{03AE}',
        b"iotatonos" => '\u{03AF}',
        b"omicrontonos" => '\u{03CC}',
        b"upsilontonos" => '\u{03CD}',
        b"omegatonos" => '\u{03CE}',
        b"iotadieresistonos" => '\u{0390}',
        b"upsilondieresistonos" => '\u{03B0}',
        b"theta1" => '\u{03D1}',
        b"phi1" => '\u{03D5}',
        b"sigma1" => '\u{03C2}',
        b"zeroinferior" => '\u{2080}',
        b"oneinferior" => '\u{2081}',
        b"twoinferior" => '\u{2082}',
        b"threeinferior" => '\u{2083}',
        b"fourinferior" => '\u{2084}',
        b"fiveinferior" => '\u{2085}',
        b"sixinferior" => '\u{2086}',
        b"seveninferior" => '\u{2087}',
        b"eightinferior" => '\u{2088}',
        b"nineinferior" => '\u{2089}',
        b"zerosuperior" => '\u{2070}',
        b"foursuperior" => '\u{2074}',
        b"fivesuperior" => '\u{2075}',
        b"sixsuperior" => '\u{2076}',
        b"sevensuperior" => '\u{2077}',
        b"eightsuperior" => '\u{2078}',
        b"ninesuperior" => '\u{2079}',
        b"plusinferior" => '\u{208A}',
        b"minusinferior" => '\u{208B}',
        b"plussuperior" => '\u{207A}',
        b"minussuperior" => '\u{207B}',
        b"parenleftsuperior" => '\u{207D}',
        b"parenrightsuperior" => '\u{207E}',
        b"oneeighth" => '\u{215B}',
        b"threeeighths" => '\u{215C}',
        b"fiveeighths" => '\u{215D}',
        b"seveneighths" => '\u{215E}',
        b"onethird" => '\u{2153}',
        b"twothirds" => '\u{2154}',
        b"copyrightsans" => '\u{00A9}',
        b"copyrightserif" => '\u{00A9}',
        b"registersans" => '\u{00AE}',
        b"registerserif" => '\u{00AE}',
        b"trademarksans" => '\u{2122}',
        b"trademarkserif" => '\u{2122}',
        b"dotlessi" => '\u{0131}',
        b"dotlessj" => '\u{0237}',
        b"germandbls" => '\u{00DF}',
        b"Agrave" => '\u{00C0}',
        b"Aacute" => '\u{00C1}',
        b"Acircumflex" => '\u{00C2}',
        b"Atilde" => '\u{00C3}',
        b"Adieresis" => '\u{00C4}',
        b"Aring" => '\u{00C5}',
        b"AE" => '\u{00C6}',
        b"AEacute" => '\u{01FC}',
        b"aeacute" => '\u{01FD}',
        b"Ccedilla" => '\u{00C7}',
        b"Egrave" => '\u{00C8}',
        b"Eacute" => '\u{00C9}',
        b"Ecircumflex" => '\u{00CA}',
        b"Edieresis" => '\u{00CB}',
        b"Igrave" => '\u{00CC}',
        b"Iacute" => '\u{00CD}',
        b"Icircumflex" => '\u{00CE}',
        b"Idieresis" => '\u{00CF}',
        b"Eth" => '\u{00D0}',
        b"Ntilde" => '\u{00D1}',
        b"Ograve" => '\u{00D2}',
        b"Oacute" => '\u{00D3}',
        b"Ocircumflex" => '\u{00D4}',
        b"Otilde" => '\u{00D5}',
        b"Odieresis" => '\u{00D6}',
        b"Oslash" => '\u{00D8}',
        b"Ugrave" => '\u{00D9}',
        b"Uacute" => '\u{00DA}',
        b"Ucircumflex" => '\u{00DB}',
        b"Udieresis" => '\u{00DC}',
        b"Yacute" => '\u{00DD}',
        b"Thorn" => '\u{00DE}',
        b"Scaron" => '\u{0160}',
        b"OE" => '\u{0152}',
        b"Ydieresis" => '\u{0178}',
        b"Zcaron" => '\u{017D}',
        b"agrave" => '\u{00E0}',
        b"aacute" => '\u{00E1}',
        b"acircumflex" => '\u{00E2}',
        b"atilde" => '\u{00E3}',
        b"adieresis" => '\u{00E4}',
        b"aring" => '\u{00E5}',
        b"ae" => '\u{00E6}',
        b"ccedilla" => '\u{00E7}',
        b"egrave" => '\u{00E8}',
        b"eacute" => '\u{00E9}',
        b"ecircumflex" => '\u{00EA}',
        b"edieresis" => '\u{00EB}',
        b"igrave" => '\u{00EC}',
        b"iacute" => '\u{00ED}',
        b"icircumflex" => '\u{00EE}',
        b"idieresis" => '\u{00EF}',
        b"eth" => '\u{00F0}',
        b"ntilde" => '\u{00F1}',
        b"ograve" => '\u{00F2}',
        b"oacute" => '\u{00F3}',
        b"ocircumflex" => '\u{00F4}',
        b"otilde" => '\u{00F5}',
        b"odieresis" => '\u{00F6}',
        b"oslash" => '\u{00F8}',
        b"ugrave" => '\u{00F9}',
        b"uacute" => '\u{00FA}',
        b"ucircumflex" => '\u{00FB}',
        b"udieresis" => '\u{00FC}',
        b"yacute" => '\u{00FD}',
        b"thorn" => '\u{00FE}',
        b"ydieresis" => '\u{00FF}',
        b"scaron" => '\u{0161}',
        b"oe" => '\u{0153}',
        b"zcaron" => '\u{017E}',
        b"Alpha" => '\u{0391}',
        b"Beta" => '\u{0392}',
        b"Gamma" => '\u{0393}',
        b"Delta" => '\u{0394}',
        b"Epsilon" => '\u{0395}',
        b"Zeta" => '\u{0396}',
        b"Eta" => '\u{0397}',
        b"Theta" => '\u{0398}',
        b"Iota" => '\u{0399}',
        b"Kappa" => '\u{039A}',
        b"Lambda" => '\u{039B}',
        b"Mu" => '\u{039C}',
        b"Nu" => '\u{039D}',
        b"Xi" => '\u{039E}',
        b"Omicron" => '\u{039F}',
        b"Pi" => '\u{03A0}',
        b"Rho" => '\u{03A1}',
        b"Sigma" => '\u{03A3}',
        b"Tau" => '\u{03A4}',
        b"Upsilon" => '\u{03A5}',
        b"Phi" => '\u{03A6}',
        b"Chi" => '\u{03A7}',
        b"Psi" => '\u{03A8}',
        b"Omega" => '\u{03A9}',
        b"alpha" => '\u{03B1}',
        b"beta" => '\u{03B2}',
        b"gamma" => '\u{03B3}',
        b"delta" => '\u{03B4}',
        b"epsilon" => '\u{03B5}',
        b"zeta" => '\u{03B6}',
        b"eta" => '\u{03B7}',
        b"theta" => '\u{03B8}',
        b"iota" => '\u{03B9}',
        b"kappa" => '\u{03BA}',
        b"lambda" => '\u{03BB}',
        b"mu" => '\u{03BC}',
        b"nu" => '\u{03BD}',
        b"xi" => '\u{03BE}',
        b"omicron" => '\u{03BF}',
        b"pi" => '\u{03C0}',
        b"rho" => '\u{03C1}',
        b"sigma" => '\u{03C3}',
        b"tau" => '\u{03C4}',
        b"upsilon" => '\u{03C5}',
        b"phi" => '\u{03C6}',
        b"chi" => '\u{03C7}',
        b"psi" => '\u{03C8}',
        b"omega" => '\u{03C9}',
        _ => return None,
    })
}

/// Adobe's own glyph-naming rule (the AGL specification,
/// adobe-type-tools/agl-specification, section 2): a name made of
/// `_`-separated components maps to the concatenation of each
/// component's own mapping - `T_h` reads "Th", `G_tildecomb` reads
/// "G" + U+0303. One deliberate divergence from the spec, which maps
/// an unresolvable component to an empty string: here any empty or
/// unknown component leaves the whole name unknown, since silently dropping
/// part of a glyph is exactly the kind of quiet data loss this reader
/// avoids (the page reads U+FFFD instead, disclosed). `f_i` never
/// reaches here - the curated table claims it
/// first as the U+FB01 ligature.
fn split_ligature(name: &[u8]) -> Option<String> {
    if !name.contains(&b'_') {
        return None;
    }
    let mut out = String::new();
    for part in name.split(|&b| b == b'_') {
        if part.is_empty() {
            return None;
        }
        out.push_str(&glyph_component(part)?);
    }
    Some(out)
}

/// Binary search over one of the sorted, generated glyph tables.
fn generated_glyph_lookup(
    table: &'static [(&'static str, &'static str)],
    name: &[u8],
) -> Option<&'static str> {
    table
        .binary_search_by(|(n, _)| n.as_bytes().cmp(name))
        .ok()
        .map(|i| table[i].1)
}

/// One glyph name (or one `_`-separated component of a ligature
/// name) resolved without splitting: a single byte is itself;
/// `uniXXXX`/`uXXXX` codepoints; then the curated table
/// (`agl_lookup` - consulted first because it deliberately differs
/// from Adobe's list in a few places: real digits for
/// `zerooldstyle`-style names instead of Private Use Area points,
/// Greek letters for `Delta`/`Omega`/`mu`, and non-AGL control and
/// TeX delimiter names); then the full AGL (`AGL_GLYPHS`); then the
/// Symbol font's delimiter pieces (`SYMBOL_PIECE_GLYPHS`) the AGL
/// only maps into the Private Use Area; then the TeX extensions
/// (`TEX_GLYPHS`) for names the AGL doesn't define.
fn glyph_component(name: &[u8]) -> Option<String> {
    if name.len() == 1 {
        return Some((name[0] as char).to_string());
    }
    if let Some(c) = uni_name_to_char(name) {
        return Some(c.to_string());
    }
    if let Some(c) = agl_lookup(name) {
        return Some(c.to_string());
    }
    generated_glyph_lookup(&AGL_GLYPHS, name)
        .or_else(|| generated_glyph_lookup(&SYMBOL_PIECE_GLYPHS, name))
        .or_else(|| generated_glyph_lookup(&TEX_GLYPHS, name))
        .map(str::to_string)
}

/// Resolves one glyph name to its text, in the AGL specification's
/// own order: drop everything from the first period (a subset or
/// variant suffix - `Euro.069` reads as `Euro`, `T_h.swash` as
/// `T_h`), then resolve the whole remaining name, then its
/// `_`-separated components. `None` is an unknown glyph error, never
/// a guessed character. A leading period (`.notdef`) is part of the
/// name itself, not a suffix.
fn glyph_to_string(glyph: &[u8]) -> Option<String> {
    let base = match glyph.iter().position(|&b| b == b'.') {
        Some(dot) if dot > 0 => &glyph[..dot],
        _ => glyph,
    };
    glyph_component(base).or_else(|| split_ligature(base))
}

/// The complete Adobe Glyph List (`glyphlist.txt`, AGL 2.0, from
    /// adobe-type-tools/agl-aglfn), minus the 192 names Adobe maps into
    /// the Private Use Area - a PUA codepoint is meaningless as data, so
    /// those glyphs (the `Asmall`-style small caps, `radicalex`) stay
    /// unknown and read as U+FFFD, except the delimiter pieces
    /// `SYMBOL_PIECE_GLYPHS` maps to real Unicode. Generated
    /// programmatically from Adobe's file (and
    /// cross-checked byte-for-byte against `pdfminer.six`'s own
    /// independent copy of it), sorted by name for `binary_search`;
    /// values are the full mapping, so the 81 multi-codepoint entries
    /// (Hebrew with points, mostly) map to their whole sequence.
    #[rustfmt::skip]
    static AGL_GLYPHS: [(&str, &str); 4089] = [
        ("A", "A"), ("AE", "\u{00C6}"), ("AEacute", "\u{01FC}"), ("AEmacron", "\u{01E2}"),
        ("Aacute", "\u{00C1}"), ("Abreve", "\u{0102}"), ("Abreveacute", "\u{1EAE}"),
        ("Abrevecyrillic", "\u{04D0}"), ("Abrevedotbelow", "\u{1EB6}"),
        ("Abrevegrave", "\u{1EB0}"), ("Abrevehookabove", "\u{1EB2}"),
        ("Abrevetilde", "\u{1EB4}"), ("Acaron", "\u{01CD}"), ("Acircle", "\u{24B6}"),
        ("Acircumflex", "\u{00C2}"), ("Acircumflexacute", "\u{1EA4}"),
        ("Acircumflexdotbelow", "\u{1EAC}"), ("Acircumflexgrave", "\u{1EA6}"),
        ("Acircumflexhookabove", "\u{1EA8}"), ("Acircumflextilde", "\u{1EAA}"),
        ("Acyrillic", "\u{0410}"), ("Adblgrave", "\u{0200}"), ("Adieresis", "\u{00C4}"),
        ("Adieresiscyrillic", "\u{04D2}"), ("Adieresismacron", "\u{01DE}"),
        ("Adotbelow", "\u{1EA0}"), ("Adotmacron", "\u{01E0}"), ("Agrave", "\u{00C0}"),
        ("Ahookabove", "\u{1EA2}"), ("Aiecyrillic", "\u{04D4}"),
        ("Ainvertedbreve", "\u{0202}"), ("Alpha", "\u{0391}"), ("Alphatonos", "\u{0386}"),
        ("Amacron", "\u{0100}"), ("Amonospace", "\u{FF21}"), ("Aogonek", "\u{0104}"),
        ("Aring", "\u{00C5}"), ("Aringacute", "\u{01FA}"), ("Aringbelow", "\u{1E00}"),
        ("Atilde", "\u{00C3}"), ("Aybarmenian", "\u{0531}"), ("B", "B"),
        ("Bcircle", "\u{24B7}"), ("Bdotaccent", "\u{1E02}"), ("Bdotbelow", "\u{1E04}"),
        ("Becyrillic", "\u{0411}"), ("Benarmenian", "\u{0532}"), ("Beta", "\u{0392}"),
        ("Bhook", "\u{0181}"), ("Blinebelow", "\u{1E06}"), ("Bmonospace", "\u{FF22}"),
        ("Btopbar", "\u{0182}"), ("C", "C"), ("Caarmenian", "\u{053E}"),
        ("Cacute", "\u{0106}"), ("Ccaron", "\u{010C}"), ("Ccedilla", "\u{00C7}"),
        ("Ccedillaacute", "\u{1E08}"), ("Ccircle", "\u{24B8}"), ("Ccircumflex", "\u{0108}"),
        ("Cdot", "\u{010A}"), ("Cdotaccent", "\u{010A}"), ("Chaarmenian", "\u{0549}"),
        ("Cheabkhasiancyrillic", "\u{04BC}"), ("Checyrillic", "\u{0427}"),
        ("Chedescenderabkhasiancyrillic", "\u{04BE}"), ("Chedescendercyrillic", "\u{04B6}"),
        ("Chedieresiscyrillic", "\u{04F4}"), ("Cheharmenian", "\u{0543}"),
        ("Chekhakassiancyrillic", "\u{04CB}"), ("Cheverticalstrokecyrillic", "\u{04B8}"),
        ("Chi", "\u{03A7}"), ("Chook", "\u{0187}"), ("Cmonospace", "\u{FF23}"),
        ("Coarmenian", "\u{0551}"), ("D", "D"), ("DZ", "\u{01F1}"), ("DZcaron", "\u{01C4}"),
        ("Daarmenian", "\u{0534}"), ("Dafrican", "\u{0189}"), ("Dcaron", "\u{010E}"),
        ("Dcedilla", "\u{1E10}"), ("Dcircle", "\u{24B9}"), ("Dcircumflexbelow", "\u{1E12}"),
        ("Dcroat", "\u{0110}"), ("Ddotaccent", "\u{1E0A}"), ("Ddotbelow", "\u{1E0C}"),
        ("Decyrillic", "\u{0414}"), ("Deicoptic", "\u{03EE}"), ("Delta", "\u{2206}"),
        ("Deltagreek", "\u{0394}"), ("Dhook", "\u{018A}"), ("Digammagreek", "\u{03DC}"),
        ("Djecyrillic", "\u{0402}"), ("Dlinebelow", "\u{1E0E}"), ("Dmonospace", "\u{FF24}"),
        ("Dslash", "\u{0110}"), ("Dtopbar", "\u{018B}"), ("Dz", "\u{01F2}"),
        ("Dzcaron", "\u{01C5}"), ("Dzeabkhasiancyrillic", "\u{04E0}"),
        ("Dzecyrillic", "\u{0405}"), ("Dzhecyrillic", "\u{040F}"), ("E", "E"),
        ("Eacute", "\u{00C9}"), ("Ebreve", "\u{0114}"), ("Ecaron", "\u{011A}"),
        ("Ecedillabreve", "\u{1E1C}"), ("Echarmenian", "\u{0535}"), ("Ecircle", "\u{24BA}"),
        ("Ecircumflex", "\u{00CA}"), ("Ecircumflexacute", "\u{1EBE}"),
        ("Ecircumflexbelow", "\u{1E18}"), ("Ecircumflexdotbelow", "\u{1EC6}"),
        ("Ecircumflexgrave", "\u{1EC0}"), ("Ecircumflexhookabove", "\u{1EC2}"),
        ("Ecircumflextilde", "\u{1EC4}"), ("Ecyrillic", "\u{0404}"), ("Edblgrave", "\u{0204}"),
        ("Edieresis", "\u{00CB}"), ("Edot", "\u{0116}"), ("Edotaccent", "\u{0116}"),
        ("Edotbelow", "\u{1EB8}"), ("Efcyrillic", "\u{0424}"), ("Egrave", "\u{00C8}"),
        ("Eharmenian", "\u{0537}"), ("Ehookabove", "\u{1EBA}"), ("Eightroman", "\u{2167}"),
        ("Einvertedbreve", "\u{0206}"), ("Eiotifiedcyrillic", "\u{0464}"),
        ("Elcyrillic", "\u{041B}"), ("Elevenroman", "\u{216A}"), ("Emacron", "\u{0112}"),
        ("Emacronacute", "\u{1E16}"), ("Emacrongrave", "\u{1E14}"), ("Emcyrillic", "\u{041C}"),
        ("Emonospace", "\u{FF25}"), ("Encyrillic", "\u{041D}"),
        ("Endescendercyrillic", "\u{04A2}"), ("Eng", "\u{014A}"),
        ("Enghecyrillic", "\u{04A4}"), ("Enhookcyrillic", "\u{04C7}"), ("Eogonek", "\u{0118}"),
        ("Eopen", "\u{0190}"), ("Epsilon", "\u{0395}"), ("Epsilontonos", "\u{0388}"),
        ("Ercyrillic", "\u{0420}"), ("Ereversed", "\u{018E}"),
        ("Ereversedcyrillic", "\u{042D}"), ("Escyrillic", "\u{0421}"),
        ("Esdescendercyrillic", "\u{04AA}"), ("Esh", "\u{01A9}"), ("Eta", "\u{0397}"),
        ("Etarmenian", "\u{0538}"), ("Etatonos", "\u{0389}"), ("Eth", "\u{00D0}"),
        ("Etilde", "\u{1EBC}"), ("Etildebelow", "\u{1E1A}"), ("Euro", "\u{20AC}"),
        ("Ezh", "\u{01B7}"), ("Ezhcaron", "\u{01EE}"), ("Ezhreversed", "\u{01B8}"), ("F", "F"),
        ("Fcircle", "\u{24BB}"), ("Fdotaccent", "\u{1E1E}"), ("Feharmenian", "\u{0556}"),
        ("Feicoptic", "\u{03E4}"), ("Fhook", "\u{0191}"), ("Fitacyrillic", "\u{0472}"),
        ("Fiveroman", "\u{2164}"), ("Fmonospace", "\u{FF26}"), ("Fourroman", "\u{2163}"),
        ("G", "G"), ("GBsquare", "\u{3387}"), ("Gacute", "\u{01F4}"), ("Gamma", "\u{0393}"),
        ("Gammaafrican", "\u{0194}"), ("Gangiacoptic", "\u{03EA}"), ("Gbreve", "\u{011E}"),
        ("Gcaron", "\u{01E6}"), ("Gcedilla", "\u{0122}"), ("Gcircle", "\u{24BC}"),
        ("Gcircumflex", "\u{011C}"), ("Gcommaaccent", "\u{0122}"), ("Gdot", "\u{0120}"),
        ("Gdotaccent", "\u{0120}"), ("Gecyrillic", "\u{0413}"), ("Ghadarmenian", "\u{0542}"),
        ("Ghemiddlehookcyrillic", "\u{0494}"), ("Ghestrokecyrillic", "\u{0492}"),
        ("Gheupturncyrillic", "\u{0490}"), ("Ghook", "\u{0193}"), ("Gimarmenian", "\u{0533}"),
        ("Gjecyrillic", "\u{0403}"), ("Gmacron", "\u{1E20}"), ("Gmonospace", "\u{FF27}"),
        ("Gsmallhook", "\u{029B}"), ("Gstroke", "\u{01E4}"), ("H", "H"),
        ("H18533", "\u{25CF}"), ("H18543", "\u{25AA}"), ("H18551", "\u{25AB}"),
        ("H22073", "\u{25A1}"), ("HPsquare", "\u{33CB}"), ("Haabkhasiancyrillic", "\u{04A8}"),
        ("Hadescendercyrillic", "\u{04B2}"), ("Hardsigncyrillic", "\u{042A}"),
        ("Hbar", "\u{0126}"), ("Hbrevebelow", "\u{1E2A}"), ("Hcedilla", "\u{1E28}"),
        ("Hcircle", "\u{24BD}"), ("Hcircumflex", "\u{0124}"), ("Hdieresis", "\u{1E26}"),
        ("Hdotaccent", "\u{1E22}"), ("Hdotbelow", "\u{1E24}"), ("Hmonospace", "\u{FF28}"),
        ("Hoarmenian", "\u{0540}"), ("Horicoptic", "\u{03E8}"), ("Hzsquare", "\u{3390}"),
        ("I", "I"), ("IAcyrillic", "\u{042F}"), ("IJ", "\u{0132}"), ("IUcyrillic", "\u{042E}"),
        ("Iacute", "\u{00CD}"), ("Ibreve", "\u{012C}"), ("Icaron", "\u{01CF}"),
        ("Icircle", "\u{24BE}"), ("Icircumflex", "\u{00CE}"), ("Icyrillic", "\u{0406}"),
        ("Idblgrave", "\u{0208}"), ("Idieresis", "\u{00CF}"), ("Idieresisacute", "\u{1E2E}"),
        ("Idieresiscyrillic", "\u{04E4}"), ("Idot", "\u{0130}"), ("Idotaccent", "\u{0130}"),
        ("Idotbelow", "\u{1ECA}"), ("Iebrevecyrillic", "\u{04D6}"), ("Iecyrillic", "\u{0415}"),
        ("Ifraktur", "\u{2111}"), ("Igrave", "\u{00CC}"), ("Ihookabove", "\u{1EC8}"),
        ("Iicyrillic", "\u{0418}"), ("Iinvertedbreve", "\u{020A}"),
        ("Iishortcyrillic", "\u{0419}"), ("Imacron", "\u{012A}"),
        ("Imacroncyrillic", "\u{04E2}"), ("Imonospace", "\u{FF29}"),
        ("Iniarmenian", "\u{053B}"), ("Iocyrillic", "\u{0401}"), ("Iogonek", "\u{012E}"),
        ("Iota", "\u{0399}"), ("Iotaafrican", "\u{0196}"), ("Iotadieresis", "\u{03AA}"),
        ("Iotatonos", "\u{038A}"), ("Istroke", "\u{0197}"), ("Itilde", "\u{0128}"),
        ("Itildebelow", "\u{1E2C}"), ("Izhitsacyrillic", "\u{0474}"),
        ("Izhitsadblgravecyrillic", "\u{0476}"), ("J", "J"), ("Jaarmenian", "\u{0541}"),
        ("Jcircle", "\u{24BF}"), ("Jcircumflex", "\u{0134}"), ("Jecyrillic", "\u{0408}"),
        ("Jheharmenian", "\u{054B}"), ("Jmonospace", "\u{FF2A}"), ("K", "K"),
        ("KBsquare", "\u{3385}"), ("KKsquare", "\u{33CD}"), ("Kabashkircyrillic", "\u{04A0}"),
        ("Kacute", "\u{1E30}"), ("Kacyrillic", "\u{041A}"),
        ("Kadescendercyrillic", "\u{049A}"), ("Kahookcyrillic", "\u{04C3}"),
        ("Kappa", "\u{039A}"), ("Kastrokecyrillic", "\u{049E}"),
        ("Kaverticalstrokecyrillic", "\u{049C}"), ("Kcaron", "\u{01E8}"),
        ("Kcedilla", "\u{0136}"), ("Kcircle", "\u{24C0}"), ("Kcommaaccent", "\u{0136}"),
        ("Kdotbelow", "\u{1E32}"), ("Keharmenian", "\u{0554}"), ("Kenarmenian", "\u{053F}"),
        ("Khacyrillic", "\u{0425}"), ("Kheicoptic", "\u{03E6}"), ("Khook", "\u{0198}"),
        ("Kjecyrillic", "\u{040C}"), ("Klinebelow", "\u{1E34}"), ("Kmonospace", "\u{FF2B}"),
        ("Koppacyrillic", "\u{0480}"), ("Koppagreek", "\u{03DE}"), ("Ksicyrillic", "\u{046E}"),
        ("L", "L"), ("LJ", "\u{01C7}"), ("Lacute", "\u{0139}"), ("Lambda", "\u{039B}"),
        ("Lcaron", "\u{013D}"), ("Lcedilla", "\u{013B}"), ("Lcircle", "\u{24C1}"),
        ("Lcircumflexbelow", "\u{1E3C}"), ("Lcommaaccent", "\u{013B}"), ("Ldot", "\u{013F}"),
        ("Ldotaccent", "\u{013F}"), ("Ldotbelow", "\u{1E36}"), ("Ldotbelowmacron", "\u{1E38}"),
        ("Liwnarmenian", "\u{053C}"), ("Lj", "\u{01C8}"), ("Ljecyrillic", "\u{0409}"),
        ("Llinebelow", "\u{1E3A}"), ("Lmonospace", "\u{FF2C}"), ("Lslash", "\u{0141}"),
        ("M", "M"), ("MBsquare", "\u{3386}"), ("Macute", "\u{1E3E}"), ("Mcircle", "\u{24C2}"),
        ("Mdotaccent", "\u{1E40}"), ("Mdotbelow", "\u{1E42}"), ("Menarmenian", "\u{0544}"),
        ("Mmonospace", "\u{FF2D}"), ("Mturned", "\u{019C}"), ("Mu", "\u{039C}"), ("N", "N"),
        ("NJ", "\u{01CA}"), ("Nacute", "\u{0143}"), ("Ncaron", "\u{0147}"),
        ("Ncedilla", "\u{0145}"), ("Ncircle", "\u{24C3}"), ("Ncircumflexbelow", "\u{1E4A}"),
        ("Ncommaaccent", "\u{0145}"), ("Ndotaccent", "\u{1E44}"), ("Ndotbelow", "\u{1E46}"),
        ("Nhookleft", "\u{019D}"), ("Nineroman", "\u{2168}"), ("Nj", "\u{01CB}"),
        ("Njecyrillic", "\u{040A}"), ("Nlinebelow", "\u{1E48}"), ("Nmonospace", "\u{FF2E}"),
        ("Nowarmenian", "\u{0546}"), ("Ntilde", "\u{00D1}"), ("Nu", "\u{039D}"), ("O", "O"),
        ("OE", "\u{0152}"), ("Oacute", "\u{00D3}"), ("Obarredcyrillic", "\u{04E8}"),
        ("Obarreddieresiscyrillic", "\u{04EA}"), ("Obreve", "\u{014E}"),
        ("Ocaron", "\u{01D1}"), ("Ocenteredtilde", "\u{019F}"), ("Ocircle", "\u{24C4}"),
        ("Ocircumflex", "\u{00D4}"), ("Ocircumflexacute", "\u{1ED0}"),
        ("Ocircumflexdotbelow", "\u{1ED8}"), ("Ocircumflexgrave", "\u{1ED2}"),
        ("Ocircumflexhookabove", "\u{1ED4}"), ("Ocircumflextilde", "\u{1ED6}"),
        ("Ocyrillic", "\u{041E}"), ("Odblacute", "\u{0150}"), ("Odblgrave", "\u{020C}"),
        ("Odieresis", "\u{00D6}"), ("Odieresiscyrillic", "\u{04E6}"),
        ("Odotbelow", "\u{1ECC}"), ("Ograve", "\u{00D2}"), ("Oharmenian", "\u{0555}"),
        ("Ohm", "\u{2126}"), ("Ohookabove", "\u{1ECE}"), ("Ohorn", "\u{01A0}"),
        ("Ohornacute", "\u{1EDA}"), ("Ohorndotbelow", "\u{1EE2}"), ("Ohorngrave", "\u{1EDC}"),
        ("Ohornhookabove", "\u{1EDE}"), ("Ohorntilde", "\u{1EE0}"),
        ("Ohungarumlaut", "\u{0150}"), ("Oi", "\u{01A2}"), ("Oinvertedbreve", "\u{020E}"),
        ("Omacron", "\u{014C}"), ("Omacronacute", "\u{1E52}"), ("Omacrongrave", "\u{1E50}"),
        ("Omega", "\u{2126}"), ("Omegacyrillic", "\u{0460}"), ("Omegagreek", "\u{03A9}"),
        ("Omegaroundcyrillic", "\u{047A}"), ("Omegatitlocyrillic", "\u{047C}"),
        ("Omegatonos", "\u{038F}"), ("Omicron", "\u{039F}"), ("Omicrontonos", "\u{038C}"),
        ("Omonospace", "\u{FF2F}"), ("Oneroman", "\u{2160}"), ("Oogonek", "\u{01EA}"),
        ("Oogonekmacron", "\u{01EC}"), ("Oopen", "\u{0186}"), ("Oslash", "\u{00D8}"),
        ("Oslashacute", "\u{01FE}"), ("Ostrokeacute", "\u{01FE}"), ("Otcyrillic", "\u{047E}"),
        ("Otilde", "\u{00D5}"), ("Otildeacute", "\u{1E4C}"), ("Otildedieresis", "\u{1E4E}"),
        ("P", "P"), ("Pacute", "\u{1E54}"), ("Pcircle", "\u{24C5}"),
        ("Pdotaccent", "\u{1E56}"), ("Pecyrillic", "\u{041F}"), ("Peharmenian", "\u{054A}"),
        ("Pemiddlehookcyrillic", "\u{04A6}"), ("Phi", "\u{03A6}"), ("Phook", "\u{01A4}"),
        ("Pi", "\u{03A0}"), ("Piwrarmenian", "\u{0553}"), ("Pmonospace", "\u{FF30}"),
        ("Psi", "\u{03A8}"), ("Psicyrillic", "\u{0470}"), ("Q", "Q"), ("Qcircle", "\u{24C6}"),
        ("Qmonospace", "\u{FF31}"), ("R", "R"), ("Raarmenian", "\u{054C}"),
        ("Racute", "\u{0154}"), ("Rcaron", "\u{0158}"), ("Rcedilla", "\u{0156}"),
        ("Rcircle", "\u{24C7}"), ("Rcommaaccent", "\u{0156}"), ("Rdblgrave", "\u{0210}"),
        ("Rdotaccent", "\u{1E58}"), ("Rdotbelow", "\u{1E5A}"), ("Rdotbelowmacron", "\u{1E5C}"),
        ("Reharmenian", "\u{0550}"), ("Rfraktur", "\u{211C}"), ("Rho", "\u{03A1}"),
        ("Rinvertedbreve", "\u{0212}"), ("Rlinebelow", "\u{1E5E}"), ("Rmonospace", "\u{FF32}"),
        ("Rsmallinverted", "\u{0281}"), ("Rsmallinvertedsuperior", "\u{02B6}"), ("S", "S"),
        ("SF010000", "\u{250C}"), ("SF020000", "\u{2514}"), ("SF030000", "\u{2510}"),
        ("SF040000", "\u{2518}"), ("SF050000", "\u{253C}"), ("SF060000", "\u{252C}"),
        ("SF070000", "\u{2534}"), ("SF080000", "\u{251C}"), ("SF090000", "\u{2524}"),
        ("SF100000", "\u{2500}"), ("SF110000", "\u{2502}"), ("SF190000", "\u{2561}"),
        ("SF200000", "\u{2562}"), ("SF210000", "\u{2556}"), ("SF220000", "\u{2555}"),
        ("SF230000", "\u{2563}"), ("SF240000", "\u{2551}"), ("SF250000", "\u{2557}"),
        ("SF260000", "\u{255D}"), ("SF270000", "\u{255C}"), ("SF280000", "\u{255B}"),
        ("SF360000", "\u{255E}"), ("SF370000", "\u{255F}"), ("SF380000", "\u{255A}"),
        ("SF390000", "\u{2554}"), ("SF400000", "\u{2569}"), ("SF410000", "\u{2566}"),
        ("SF420000", "\u{2560}"), ("SF430000", "\u{2550}"), ("SF440000", "\u{256C}"),
        ("SF450000", "\u{2567}"), ("SF460000", "\u{2568}"), ("SF470000", "\u{2564}"),
        ("SF480000", "\u{2565}"), ("SF490000", "\u{2559}"), ("SF500000", "\u{2558}"),
        ("SF510000", "\u{2552}"), ("SF520000", "\u{2553}"), ("SF530000", "\u{256B}"),
        ("SF540000", "\u{256A}"), ("Sacute", "\u{015A}"), ("Sacutedotaccent", "\u{1E64}"),
        ("Sampigreek", "\u{03E0}"), ("Scaron", "\u{0160}"), ("Scarondotaccent", "\u{1E66}"),
        ("Scedilla", "\u{015E}"), ("Schwa", "\u{018F}"), ("Schwacyrillic", "\u{04D8}"),
        ("Schwadieresiscyrillic", "\u{04DA}"), ("Scircle", "\u{24C8}"),
        ("Scircumflex", "\u{015C}"), ("Scommaaccent", "\u{0218}"), ("Sdotaccent", "\u{1E60}"),
        ("Sdotbelow", "\u{1E62}"), ("Sdotbelowdotaccent", "\u{1E68}"),
        ("Seharmenian", "\u{054D}"), ("Sevenroman", "\u{2166}"), ("Shaarmenian", "\u{0547}"),
        ("Shacyrillic", "\u{0428}"), ("Shchacyrillic", "\u{0429}"), ("Sheicoptic", "\u{03E2}"),
        ("Shhacyrillic", "\u{04BA}"), ("Shimacoptic", "\u{03EC}"), ("Sigma", "\u{03A3}"),
        ("Sixroman", "\u{2165}"), ("Smonospace", "\u{FF33}"), ("Softsigncyrillic", "\u{042C}"),
        ("Stigmagreek", "\u{03DA}"), ("T", "T"), ("Tau", "\u{03A4}"), ("Tbar", "\u{0166}"),
        ("Tcaron", "\u{0164}"), ("Tcedilla", "\u{0162}"), ("Tcircle", "\u{24C9}"),
        ("Tcircumflexbelow", "\u{1E70}"), ("Tcommaaccent", "\u{0162}"),
        ("Tdotaccent", "\u{1E6A}"), ("Tdotbelow", "\u{1E6C}"), ("Tecyrillic", "\u{0422}"),
        ("Tedescendercyrillic", "\u{04AC}"), ("Tenroman", "\u{2169}"),
        ("Tetsecyrillic", "\u{04B4}"), ("Theta", "\u{0398}"), ("Thook", "\u{01AC}"),
        ("Thorn", "\u{00DE}"), ("Threeroman", "\u{2162}"), ("Tiwnarmenian", "\u{054F}"),
        ("Tlinebelow", "\u{1E6E}"), ("Tmonospace", "\u{FF34}"), ("Toarmenian", "\u{0539}"),
        ("Tonefive", "\u{01BC}"), ("Tonesix", "\u{0184}"), ("Tonetwo", "\u{01A7}"),
        ("Tretroflexhook", "\u{01AE}"), ("Tsecyrillic", "\u{0426}"),
        ("Tshecyrillic", "\u{040B}"), ("Twelveroman", "\u{216B}"), ("Tworoman", "\u{2161}"),
        ("U", "U"), ("Uacute", "\u{00DA}"), ("Ubreve", "\u{016C}"), ("Ucaron", "\u{01D3}"),
        ("Ucircle", "\u{24CA}"), ("Ucircumflex", "\u{00DB}"), ("Ucircumflexbelow", "\u{1E76}"),
        ("Ucyrillic", "\u{0423}"), ("Udblacute", "\u{0170}"), ("Udblgrave", "\u{0214}"),
        ("Udieresis", "\u{00DC}"), ("Udieresisacute", "\u{01D7}"),
        ("Udieresisbelow", "\u{1E72}"), ("Udieresiscaron", "\u{01D9}"),
        ("Udieresiscyrillic", "\u{04F0}"), ("Udieresisgrave", "\u{01DB}"),
        ("Udieresismacron", "\u{01D5}"), ("Udotbelow", "\u{1EE4}"), ("Ugrave", "\u{00D9}"),
        ("Uhookabove", "\u{1EE6}"), ("Uhorn", "\u{01AF}"), ("Uhornacute", "\u{1EE8}"),
        ("Uhorndotbelow", "\u{1EF0}"), ("Uhorngrave", "\u{1EEA}"),
        ("Uhornhookabove", "\u{1EEC}"), ("Uhorntilde", "\u{1EEE}"),
        ("Uhungarumlaut", "\u{0170}"), ("Uhungarumlautcyrillic", "\u{04F2}"),
        ("Uinvertedbreve", "\u{0216}"), ("Ukcyrillic", "\u{0478}"), ("Umacron", "\u{016A}"),
        ("Umacroncyrillic", "\u{04EE}"), ("Umacrondieresis", "\u{1E7A}"),
        ("Umonospace", "\u{FF35}"), ("Uogonek", "\u{0172}"), ("Upsilon", "\u{03A5}"),
        ("Upsilon1", "\u{03D2}"), ("Upsilonacutehooksymbolgreek", "\u{03D3}"),
        ("Upsilonafrican", "\u{01B1}"), ("Upsilondieresis", "\u{03AB}"),
        ("Upsilondieresishooksymbolgreek", "\u{03D4}"), ("Upsilonhooksymbol", "\u{03D2}"),
        ("Upsilontonos", "\u{038E}"), ("Uring", "\u{016E}"), ("Ushortcyrillic", "\u{040E}"),
        ("Ustraightcyrillic", "\u{04AE}"), ("Ustraightstrokecyrillic", "\u{04B0}"),
        ("Utilde", "\u{0168}"), ("Utildeacute", "\u{1E78}"), ("Utildebelow", "\u{1E74}"),
        ("V", "V"), ("Vcircle", "\u{24CB}"), ("Vdotbelow", "\u{1E7E}"),
        ("Vecyrillic", "\u{0412}"), ("Vewarmenian", "\u{054E}"), ("Vhook", "\u{01B2}"),
        ("Vmonospace", "\u{FF36}"), ("Voarmenian", "\u{0548}"), ("Vtilde", "\u{1E7C}"),
        ("W", "W"), ("Wacute", "\u{1E82}"), ("Wcircle", "\u{24CC}"),
        ("Wcircumflex", "\u{0174}"), ("Wdieresis", "\u{1E84}"), ("Wdotaccent", "\u{1E86}"),
        ("Wdotbelow", "\u{1E88}"), ("Wgrave", "\u{1E80}"), ("Wmonospace", "\u{FF37}"),
        ("X", "X"), ("Xcircle", "\u{24CD}"), ("Xdieresis", "\u{1E8C}"),
        ("Xdotaccent", "\u{1E8A}"), ("Xeharmenian", "\u{053D}"), ("Xi", "\u{039E}"),
        ("Xmonospace", "\u{FF38}"), ("Y", "Y"), ("Yacute", "\u{00DD}"),
        ("Yatcyrillic", "\u{0462}"), ("Ycircle", "\u{24CE}"), ("Ycircumflex", "\u{0176}"),
        ("Ydieresis", "\u{0178}"), ("Ydotaccent", "\u{1E8E}"), ("Ydotbelow", "\u{1EF4}"),
        ("Yericyrillic", "\u{042B}"), ("Yerudieresiscyrillic", "\u{04F8}"),
        ("Ygrave", "\u{1EF2}"), ("Yhook", "\u{01B3}"), ("Yhookabove", "\u{1EF6}"),
        ("Yiarmenian", "\u{0545}"), ("Yicyrillic", "\u{0407}"), ("Yiwnarmenian", "\u{0552}"),
        ("Ymonospace", "\u{FF39}"), ("Ytilde", "\u{1EF8}"), ("Yusbigcyrillic", "\u{046A}"),
        ("Yusbigiotifiedcyrillic", "\u{046C}"), ("Yuslittlecyrillic", "\u{0466}"),
        ("Yuslittleiotifiedcyrillic", "\u{0468}"), ("Z", "Z"), ("Zaarmenian", "\u{0536}"),
        ("Zacute", "\u{0179}"), ("Zcaron", "\u{017D}"), ("Zcircle", "\u{24CF}"),
        ("Zcircumflex", "\u{1E90}"), ("Zdot", "\u{017B}"), ("Zdotaccent", "\u{017B}"),
        ("Zdotbelow", "\u{1E92}"), ("Zecyrillic", "\u{0417}"),
        ("Zedescendercyrillic", "\u{0498}"), ("Zedieresiscyrillic", "\u{04DE}"),
        ("Zeta", "\u{0396}"), ("Zhearmenian", "\u{053A}"), ("Zhebrevecyrillic", "\u{04C1}"),
        ("Zhecyrillic", "\u{0416}"), ("Zhedescendercyrillic", "\u{0496}"),
        ("Zhedieresiscyrillic", "\u{04DC}"), ("Zlinebelow", "\u{1E94}"),
        ("Zmonospace", "\u{FF3A}"), ("Zstroke", "\u{01B5}"), ("a", "a"),
        ("aabengali", "\u{0986}"), ("aacute", "\u{00E1}"), ("aadeva", "\u{0906}"),
        ("aagujarati", "\u{0A86}"), ("aagurmukhi", "\u{0A06}"),
        ("aamatragurmukhi", "\u{0A3E}"), ("aarusquare", "\u{3303}"),
        ("aavowelsignbengali", "\u{09BE}"), ("aavowelsigndeva", "\u{093E}"),
        ("aavowelsigngujarati", "\u{0ABE}"), ("abbreviationmarkarmenian", "\u{055F}"),
        ("abbreviationsigndeva", "\u{0970}"), ("abengali", "\u{0985}"),
        ("abopomofo", "\u{311A}"), ("abreve", "\u{0103}"), ("abreveacute", "\u{1EAF}"),
        ("abrevecyrillic", "\u{04D1}"), ("abrevedotbelow", "\u{1EB7}"),
        ("abrevegrave", "\u{1EB1}"), ("abrevehookabove", "\u{1EB3}"),
        ("abrevetilde", "\u{1EB5}"), ("acaron", "\u{01CE}"), ("acircle", "\u{24D0}"),
        ("acircumflex", "\u{00E2}"), ("acircumflexacute", "\u{1EA5}"),
        ("acircumflexdotbelow", "\u{1EAD}"), ("acircumflexgrave", "\u{1EA7}"),
        ("acircumflexhookabove", "\u{1EA9}"), ("acircumflextilde", "\u{1EAB}"),
        ("acute", "\u{00B4}"), ("acutebelowcmb", "\u{0317}"), ("acutecmb", "\u{0301}"),
        ("acutecomb", "\u{0301}"), ("acutedeva", "\u{0954}"), ("acutelowmod", "\u{02CF}"),
        ("acutetonecmb", "\u{0341}"), ("acyrillic", "\u{0430}"), ("adblgrave", "\u{0201}"),
        ("addakgurmukhi", "\u{0A71}"), ("adeva", "\u{0905}"), ("adieresis", "\u{00E4}"),
        ("adieresiscyrillic", "\u{04D3}"), ("adieresismacron", "\u{01DF}"),
        ("adotbelow", "\u{1EA1}"), ("adotmacron", "\u{01E1}"), ("ae", "\u{00E6}"),
        ("aeacute", "\u{01FD}"), ("aekorean", "\u{3150}"), ("aemacron", "\u{01E3}"),
        ("afii00208", "\u{2015}"), ("afii08941", "\u{20A4}"), ("afii10017", "\u{0410}"),
        ("afii10018", "\u{0411}"), ("afii10019", "\u{0412}"), ("afii10020", "\u{0413}"),
        ("afii10021", "\u{0414}"), ("afii10022", "\u{0415}"), ("afii10023", "\u{0401}"),
        ("afii10024", "\u{0416}"), ("afii10025", "\u{0417}"), ("afii10026", "\u{0418}"),
        ("afii10027", "\u{0419}"), ("afii10028", "\u{041A}"), ("afii10029", "\u{041B}"),
        ("afii10030", "\u{041C}"), ("afii10031", "\u{041D}"), ("afii10032", "\u{041E}"),
        ("afii10033", "\u{041F}"), ("afii10034", "\u{0420}"), ("afii10035", "\u{0421}"),
        ("afii10036", "\u{0422}"), ("afii10037", "\u{0423}"), ("afii10038", "\u{0424}"),
        ("afii10039", "\u{0425}"), ("afii10040", "\u{0426}"), ("afii10041", "\u{0427}"),
        ("afii10042", "\u{0428}"), ("afii10043", "\u{0429}"), ("afii10044", "\u{042A}"),
        ("afii10045", "\u{042B}"), ("afii10046", "\u{042C}"), ("afii10047", "\u{042D}"),
        ("afii10048", "\u{042E}"), ("afii10049", "\u{042F}"), ("afii10050", "\u{0490}"),
        ("afii10051", "\u{0402}"), ("afii10052", "\u{0403}"), ("afii10053", "\u{0404}"),
        ("afii10054", "\u{0405}"), ("afii10055", "\u{0406}"), ("afii10056", "\u{0407}"),
        ("afii10057", "\u{0408}"), ("afii10058", "\u{0409}"), ("afii10059", "\u{040A}"),
        ("afii10060", "\u{040B}"), ("afii10061", "\u{040C}"), ("afii10062", "\u{040E}"),
        ("afii10065", "\u{0430}"), ("afii10066", "\u{0431}"), ("afii10067", "\u{0432}"),
        ("afii10068", "\u{0433}"), ("afii10069", "\u{0434}"), ("afii10070", "\u{0435}"),
        ("afii10071", "\u{0451}"), ("afii10072", "\u{0436}"), ("afii10073", "\u{0437}"),
        ("afii10074", "\u{0438}"), ("afii10075", "\u{0439}"), ("afii10076", "\u{043A}"),
        ("afii10077", "\u{043B}"), ("afii10078", "\u{043C}"), ("afii10079", "\u{043D}"),
        ("afii10080", "\u{043E}"), ("afii10081", "\u{043F}"), ("afii10082", "\u{0440}"),
        ("afii10083", "\u{0441}"), ("afii10084", "\u{0442}"), ("afii10085", "\u{0443}"),
        ("afii10086", "\u{0444}"), ("afii10087", "\u{0445}"), ("afii10088", "\u{0446}"),
        ("afii10089", "\u{0447}"), ("afii10090", "\u{0448}"), ("afii10091", "\u{0449}"),
        ("afii10092", "\u{044A}"), ("afii10093", "\u{044B}"), ("afii10094", "\u{044C}"),
        ("afii10095", "\u{044D}"), ("afii10096", "\u{044E}"), ("afii10097", "\u{044F}"),
        ("afii10098", "\u{0491}"), ("afii10099", "\u{0452}"), ("afii10100", "\u{0453}"),
        ("afii10101", "\u{0454}"), ("afii10102", "\u{0455}"), ("afii10103", "\u{0456}"),
        ("afii10104", "\u{0457}"), ("afii10105", "\u{0458}"), ("afii10106", "\u{0459}"),
        ("afii10107", "\u{045A}"), ("afii10108", "\u{045B}"), ("afii10109", "\u{045C}"),
        ("afii10110", "\u{045E}"), ("afii10145", "\u{040F}"), ("afii10146", "\u{0462}"),
        ("afii10147", "\u{0472}"), ("afii10148", "\u{0474}"), ("afii10193", "\u{045F}"),
        ("afii10194", "\u{0463}"), ("afii10195", "\u{0473}"), ("afii10196", "\u{0475}"),
        ("afii10846", "\u{04D9}"), ("afii299", "\u{200E}"), ("afii300", "\u{200F}"),
        ("afii301", "\u{200D}"), ("afii57381", "\u{066A}"), ("afii57388", "\u{060C}"),
        ("afii57392", "\u{0660}"), ("afii57393", "\u{0661}"), ("afii57394", "\u{0662}"),
        ("afii57395", "\u{0663}"), ("afii57396", "\u{0664}"), ("afii57397", "\u{0665}"),
        ("afii57398", "\u{0666}"), ("afii57399", "\u{0667}"), ("afii57400", "\u{0668}"),
        ("afii57401", "\u{0669}"), ("afii57403", "\u{061B}"), ("afii57407", "\u{061F}"),
        ("afii57409", "\u{0621}"), ("afii57410", "\u{0622}"), ("afii57411", "\u{0623}"),
        ("afii57412", "\u{0624}"), ("afii57413", "\u{0625}"), ("afii57414", "\u{0626}"),
        ("afii57415", "\u{0627}"), ("afii57416", "\u{0628}"), ("afii57417", "\u{0629}"),
        ("afii57418", "\u{062A}"), ("afii57419", "\u{062B}"), ("afii57420", "\u{062C}"),
        ("afii57421", "\u{062D}"), ("afii57422", "\u{062E}"), ("afii57423", "\u{062F}"),
        ("afii57424", "\u{0630}"), ("afii57425", "\u{0631}"), ("afii57426", "\u{0632}"),
        ("afii57427", "\u{0633}"), ("afii57428", "\u{0634}"), ("afii57429", "\u{0635}"),
        ("afii57430", "\u{0636}"), ("afii57431", "\u{0637}"), ("afii57432", "\u{0638}"),
        ("afii57433", "\u{0639}"), ("afii57434", "\u{063A}"), ("afii57440", "\u{0640}"),
        ("afii57441", "\u{0641}"), ("afii57442", "\u{0642}"), ("afii57443", "\u{0643}"),
        ("afii57444", "\u{0644}"), ("afii57445", "\u{0645}"), ("afii57446", "\u{0646}"),
        ("afii57448", "\u{0648}"), ("afii57449", "\u{0649}"), ("afii57450", "\u{064A}"),
        ("afii57451", "\u{064B}"), ("afii57452", "\u{064C}"), ("afii57453", "\u{064D}"),
        ("afii57454", "\u{064E}"), ("afii57455", "\u{064F}"), ("afii57456", "\u{0650}"),
        ("afii57457", "\u{0651}"), ("afii57458", "\u{0652}"), ("afii57470", "\u{0647}"),
        ("afii57505", "\u{06A4}"), ("afii57506", "\u{067E}"), ("afii57507", "\u{0686}"),
        ("afii57508", "\u{0698}"), ("afii57509", "\u{06AF}"), ("afii57511", "\u{0679}"),
        ("afii57512", "\u{0688}"), ("afii57513", "\u{0691}"), ("afii57514", "\u{06BA}"),
        ("afii57519", "\u{06D2}"), ("afii57534", "\u{06D5}"), ("afii57636", "\u{20AA}"),
        ("afii57645", "\u{05BE}"), ("afii57658", "\u{05C3}"), ("afii57664", "\u{05D0}"),
        ("afii57665", "\u{05D1}"), ("afii57666", "\u{05D2}"), ("afii57667", "\u{05D3}"),
        ("afii57668", "\u{05D4}"), ("afii57669", "\u{05D5}"), ("afii57670", "\u{05D6}"),
        ("afii57671", "\u{05D7}"), ("afii57672", "\u{05D8}"), ("afii57673", "\u{05D9}"),
        ("afii57674", "\u{05DA}"), ("afii57675", "\u{05DB}"), ("afii57676", "\u{05DC}"),
        ("afii57677", "\u{05DD}"), ("afii57678", "\u{05DE}"), ("afii57679", "\u{05DF}"),
        ("afii57680", "\u{05E0}"), ("afii57681", "\u{05E1}"), ("afii57682", "\u{05E2}"),
        ("afii57683", "\u{05E3}"), ("afii57684", "\u{05E4}"), ("afii57685", "\u{05E5}"),
        ("afii57686", "\u{05E6}"), ("afii57687", "\u{05E7}"), ("afii57688", "\u{05E8}"),
        ("afii57689", "\u{05E9}"), ("afii57690", "\u{05EA}"), ("afii57694", "\u{FB2A}"),
        ("afii57695", "\u{FB2B}"), ("afii57700", "\u{FB4B}"), ("afii57705", "\u{FB1F}"),
        ("afii57716", "\u{05F0}"), ("afii57717", "\u{05F1}"), ("afii57718", "\u{05F2}"),
        ("afii57723", "\u{FB35}"), ("afii57793", "\u{05B4}"), ("afii57794", "\u{05B5}"),
        ("afii57795", "\u{05B6}"), ("afii57796", "\u{05BB}"), ("afii57797", "\u{05B8}"),
        ("afii57798", "\u{05B7}"), ("afii57799", "\u{05B0}"), ("afii57800", "\u{05B2}"),
        ("afii57801", "\u{05B1}"), ("afii57802", "\u{05B3}"), ("afii57803", "\u{05C2}"),
        ("afii57804", "\u{05C1}"), ("afii57806", "\u{05B9}"), ("afii57807", "\u{05BC}"),
        ("afii57839", "\u{05BD}"), ("afii57841", "\u{05BF}"), ("afii57842", "\u{05C0}"),
        ("afii57929", "\u{02BC}"), ("afii61248", "\u{2105}"), ("afii61289", "\u{2113}"),
        ("afii61352", "\u{2116}"), ("afii61573", "\u{202C}"), ("afii61574", "\u{202D}"),
        ("afii61575", "\u{202E}"), ("afii61664", "\u{200C}"), ("afii63167", "\u{066D}"),
        ("afii64937", "\u{02BD}"), ("agrave", "\u{00E0}"), ("agujarati", "\u{0A85}"),
        ("agurmukhi", "\u{0A05}"), ("ahiragana", "\u{3042}"), ("ahookabove", "\u{1EA3}"),
        ("aibengali", "\u{0990}"), ("aibopomofo", "\u{311E}"), ("aideva", "\u{0910}"),
        ("aiecyrillic", "\u{04D5}"), ("aigujarati", "\u{0A90}"), ("aigurmukhi", "\u{0A10}"),
        ("aimatragurmukhi", "\u{0A48}"), ("ainarabic", "\u{0639}"),
        ("ainfinalarabic", "\u{FECA}"), ("aininitialarabic", "\u{FECB}"),
        ("ainmedialarabic", "\u{FECC}"), ("ainvertedbreve", "\u{0203}"),
        ("aivowelsignbengali", "\u{09C8}"), ("aivowelsigndeva", "\u{0948}"),
        ("aivowelsigngujarati", "\u{0AC8}"), ("akatakana", "\u{30A2}"),
        ("akatakanahalfwidth", "\u{FF71}"), ("akorean", "\u{314F}"), ("alef", "\u{05D0}"),
        ("alefarabic", "\u{0627}"), ("alefdageshhebrew", "\u{FB30}"),
        ("aleffinalarabic", "\u{FE8E}"), ("alefhamzaabovearabic", "\u{0623}"),
        ("alefhamzaabovefinalarabic", "\u{FE84}"), ("alefhamzabelowarabic", "\u{0625}"),
        ("alefhamzabelowfinalarabic", "\u{FE88}"), ("alefhebrew", "\u{05D0}"),
        ("aleflamedhebrew", "\u{FB4F}"), ("alefmaddaabovearabic", "\u{0622}"),
        ("alefmaddaabovefinalarabic", "\u{FE82}"), ("alefmaksuraarabic", "\u{0649}"),
        ("alefmaksurafinalarabic", "\u{FEF0}"), ("alefmaksurainitialarabic", "\u{FEF3}"),
        ("alefmaksuramedialarabic", "\u{FEF4}"), ("alefpatahhebrew", "\u{FB2E}"),
        ("alefqamatshebrew", "\u{FB2F}"), ("aleph", "\u{2135}"), ("allequal", "\u{224C}"),
        ("alpha", "\u{03B1}"), ("alphatonos", "\u{03AC}"), ("amacron", "\u{0101}"),
        ("amonospace", "\u{FF41}"), ("ampersand", "&"), ("ampersandmonospace", "\u{FF06}"),
        ("amsquare", "\u{33C2}"), ("anbopomofo", "\u{3122}"), ("angbopomofo", "\u{3124}"),
        ("angkhankhuthai", "\u{0E5A}"), ("angle", "\u{2220}"),
        ("anglebracketleft", "\u{3008}"), ("anglebracketleftvertical", "\u{FE3F}"),
        ("anglebracketright", "\u{3009}"), ("anglebracketrightvertical", "\u{FE40}"),
        ("angleleft", "\u{2329}"), ("angleright", "\u{232A}"), ("angstrom", "\u{212B}"),
        ("anoteleia", "\u{0387}"), ("anudattadeva", "\u{0952}"),
        ("anusvarabengali", "\u{0982}"), ("anusvaradeva", "\u{0902}"),
        ("anusvaragujarati", "\u{0A82}"), ("aogonek", "\u{0105}"),
        ("apaatosquare", "\u{3300}"), ("aparen", "\u{249C}"),
        ("apostrophearmenian", "\u{055A}"), ("apostrophemod", "\u{02BC}"),
        ("approaches", "\u{2250}"), ("approxequal", "\u{2248}"),
        ("approxequalorimage", "\u{2252}"), ("approximatelyequal", "\u{2245}"),
        ("araeaekorean", "\u{318E}"), ("araeakorean", "\u{318D}"), ("arc", "\u{2312}"),
        ("arighthalfring", "\u{1E9A}"), ("aring", "\u{00E5}"), ("aringacute", "\u{01FB}"),
        ("aringbelow", "\u{1E01}"), ("arrowboth", "\u{2194}"), ("arrowdashdown", "\u{21E3}"),
        ("arrowdashleft", "\u{21E0}"), ("arrowdashright", "\u{21E2}"),
        ("arrowdashup", "\u{21E1}"), ("arrowdblboth", "\u{21D4}"),
        ("arrowdbldown", "\u{21D3}"), ("arrowdblleft", "\u{21D0}"),
        ("arrowdblright", "\u{21D2}"), ("arrowdblup", "\u{21D1}"), ("arrowdown", "\u{2193}"),
        ("arrowdownleft", "\u{2199}"), ("arrowdownright", "\u{2198}"),
        ("arrowdownwhite", "\u{21E9}"), ("arrowheaddownmod", "\u{02C5}"),
        ("arrowheadleftmod", "\u{02C2}"), ("arrowheadrightmod", "\u{02C3}"),
        ("arrowheadupmod", "\u{02C4}"), ("arrowleft", "\u{2190}"),
        ("arrowleftdbl", "\u{21D0}"), ("arrowleftdblstroke", "\u{21CD}"),
        ("arrowleftoverright", "\u{21C6}"), ("arrowleftwhite", "\u{21E6}"),
        ("arrowright", "\u{2192}"), ("arrowrightdblstroke", "\u{21CF}"),
        ("arrowrightheavy", "\u{279E}"), ("arrowrightoverleft", "\u{21C4}"),
        ("arrowrightwhite", "\u{21E8}"), ("arrowtableft", "\u{21E4}"),
        ("arrowtabright", "\u{21E5}"), ("arrowup", "\u{2191}"), ("arrowupdn", "\u{2195}"),
        ("arrowupdnbse", "\u{21A8}"), ("arrowupdownbase", "\u{21A8}"),
        ("arrowupleft", "\u{2196}"), ("arrowupleftofdown", "\u{21C5}"),
        ("arrowupright", "\u{2197}"), ("arrowupwhite", "\u{21E7}"), ("asciicircum", "^"),
        ("asciicircummonospace", "\u{FF3E}"), ("asciitilde", "~"),
        ("asciitildemonospace", "\u{FF5E}"), ("ascript", "\u{0251}"),
        ("ascriptturned", "\u{0252}"), ("asmallhiragana", "\u{3041}"),
        ("asmallkatakana", "\u{30A1}"), ("asmallkatakanahalfwidth", "\u{FF67}"),
        ("asterisk", "*"), ("asteriskaltonearabic", "\u{066D}"),
        ("asteriskarabic", "\u{066D}"), ("asteriskmath", "\u{2217}"),
        ("asteriskmonospace", "\u{FF0A}"), ("asterisksmall", "\u{FE61}"),
        ("asterism", "\u{2042}"), ("asymptoticallyequal", "\u{2243}"), ("at", "@"),
        ("atilde", "\u{00E3}"), ("atmonospace", "\u{FF20}"), ("atsmall", "\u{FE6B}"),
        ("aturned", "\u{0250}"), ("aubengali", "\u{0994}"), ("aubopomofo", "\u{3120}"),
        ("audeva", "\u{0914}"), ("augujarati", "\u{0A94}"), ("augurmukhi", "\u{0A14}"),
        ("aulengthmarkbengali", "\u{09D7}"), ("aumatragurmukhi", "\u{0A4C}"),
        ("auvowelsignbengali", "\u{09CC}"), ("auvowelsigndeva", "\u{094C}"),
        ("auvowelsigngujarati", "\u{0ACC}"), ("avagrahadeva", "\u{093D}"),
        ("aybarmenian", "\u{0561}"), ("ayin", "\u{05E2}"), ("ayinaltonehebrew", "\u{FB20}"),
        ("ayinhebrew", "\u{05E2}"), ("b", "b"), ("babengali", "\u{09AC}"),
        ("backslash", "\u{005C}"), ("backslashmonospace", "\u{FF3C}"), ("badeva", "\u{092C}"),
        ("bagujarati", "\u{0AAC}"), ("bagurmukhi", "\u{0A2C}"), ("bahiragana", "\u{3070}"),
        ("bahtthai", "\u{0E3F}"), ("bakatakana", "\u{30D0}"), ("bar", "|"),
        ("barmonospace", "\u{FF5C}"), ("bbopomofo", "\u{3105}"), ("bcircle", "\u{24D1}"),
        ("bdotaccent", "\u{1E03}"), ("bdotbelow", "\u{1E05}"),
        ("beamedsixteenthnotes", "\u{266C}"), ("because", "\u{2235}"),
        ("becyrillic", "\u{0431}"), ("beharabic", "\u{0628}"), ("behfinalarabic", "\u{FE90}"),
        ("behinitialarabic", "\u{FE91}"), ("behiragana", "\u{3079}"),
        ("behmedialarabic", "\u{FE92}"), ("behmeeminitialarabic", "\u{FC9F}"),
        ("behmeemisolatedarabic", "\u{FC08}"), ("behnoonfinalarabic", "\u{FC6D}"),
        ("bekatakana", "\u{30D9}"), ("benarmenian", "\u{0562}"), ("bet", "\u{05D1}"),
        ("beta", "\u{03B2}"), ("betasymbolgreek", "\u{03D0}"), ("betdagesh", "\u{FB31}"),
        ("betdageshhebrew", "\u{FB31}"), ("bethebrew", "\u{05D1}"),
        ("betrafehebrew", "\u{FB4C}"), ("bhabengali", "\u{09AD}"), ("bhadeva", "\u{092D}"),
        ("bhagujarati", "\u{0AAD}"), ("bhagurmukhi", "\u{0A2D}"), ("bhook", "\u{0253}"),
        ("bihiragana", "\u{3073}"), ("bikatakana", "\u{30D3}"), ("bilabialclick", "\u{0298}"),
        ("bindigurmukhi", "\u{0A02}"), ("birusquare", "\u{3331}"), ("blackcircle", "\u{25CF}"),
        ("blackdiamond", "\u{25C6}"), ("blackdownpointingtriangle", "\u{25BC}"),
        ("blackleftpointingpointer", "\u{25C4}"), ("blackleftpointingtriangle", "\u{25C0}"),
        ("blacklenticularbracketleft", "\u{3010}"),
        ("blacklenticularbracketleftvertical", "\u{FE3B}"),
        ("blacklenticularbracketright", "\u{3011}"),
        ("blacklenticularbracketrightvertical", "\u{FE3C}"),
        ("blacklowerlefttriangle", "\u{25E3}"), ("blacklowerrighttriangle", "\u{25E2}"),
        ("blackrectangle", "\u{25AC}"), ("blackrightpointingpointer", "\u{25BA}"),
        ("blackrightpointingtriangle", "\u{25B6}"), ("blacksmallsquare", "\u{25AA}"),
        ("blacksmilingface", "\u{263B}"), ("blacksquare", "\u{25A0}"),
        ("blackstar", "\u{2605}"), ("blackupperlefttriangle", "\u{25E4}"),
        ("blackupperrighttriangle", "\u{25E5}"), ("blackuppointingsmalltriangle", "\u{25B4}"),
        ("blackuppointingtriangle", "\u{25B2}"), ("blank", "\u{2423}"),
        ("blinebelow", "\u{1E07}"), ("block", "\u{2588}"), ("bmonospace", "\u{FF42}"),
        ("bobaimaithai", "\u{0E1A}"), ("bohiragana", "\u{307C}"), ("bokatakana", "\u{30DC}"),
        ("bparen", "\u{249D}"), ("bqsquare", "\u{33C3}"), ("braceleft", "{"),
        ("braceleftmonospace", "\u{FF5B}"), ("braceleftsmall", "\u{FE5B}"),
        ("braceleftvertical", "\u{FE37}"), ("braceright", "}"),
        ("bracerightmonospace", "\u{FF5D}"), ("bracerightsmall", "\u{FE5C}"),
        ("bracerightvertical", "\u{FE38}"), ("bracketleft", "["),
        ("bracketleftmonospace", "\u{FF3B}"), ("bracketright", "]"),
        ("bracketrightmonospace", "\u{FF3D}"), ("breve", "\u{02D8}"),
        ("brevebelowcmb", "\u{032E}"), ("brevecmb", "\u{0306}"),
        ("breveinvertedbelowcmb", "\u{032F}"), ("breveinvertedcmb", "\u{0311}"),
        ("breveinverteddoublecmb", "\u{0361}"), ("bridgebelowcmb", "\u{032A}"),
        ("bridgeinvertedbelowcmb", "\u{033A}"), ("brokenbar", "\u{00A6}"),
        ("bstroke", "\u{0180}"), ("btopbar", "\u{0183}"), ("buhiragana", "\u{3076}"),
        ("bukatakana", "\u{30D6}"), ("bullet", "\u{2022}"), ("bulletinverse", "\u{25D8}"),
        ("bulletoperator", "\u{2219}"), ("bullseye", "\u{25CE}"), ("c", "c"),
        ("caarmenian", "\u{056E}"), ("cabengali", "\u{099A}"), ("cacute", "\u{0107}"),
        ("cadeva", "\u{091A}"), ("cagujarati", "\u{0A9A}"), ("cagurmukhi", "\u{0A1A}"),
        ("calsquare", "\u{3388}"), ("candrabindubengali", "\u{0981}"),
        ("candrabinducmb", "\u{0310}"), ("candrabindudeva", "\u{0901}"),
        ("candrabindugujarati", "\u{0A81}"), ("capslock", "\u{21EA}"), ("careof", "\u{2105}"),
        ("caron", "\u{02C7}"), ("caronbelowcmb", "\u{032C}"), ("caroncmb", "\u{030C}"),
        ("carriagereturn", "\u{21B5}"), ("cbopomofo", "\u{3118}"), ("ccaron", "\u{010D}"),
        ("ccedilla", "\u{00E7}"), ("ccedillaacute", "\u{1E09}"), ("ccircle", "\u{24D2}"),
        ("ccircumflex", "\u{0109}"), ("ccurl", "\u{0255}"), ("cdot", "\u{010B}"),
        ("cdotaccent", "\u{010B}"), ("cdsquare", "\u{33C5}"), ("cedilla", "\u{00B8}"),
        ("cedillacmb", "\u{0327}"), ("cent", "\u{00A2}"), ("centigrade", "\u{2103}"),
        ("centmonospace", "\u{FFE0}"), ("chaarmenian", "\u{0579}"), ("chabengali", "\u{099B}"),
        ("chadeva", "\u{091B}"), ("chagujarati", "\u{0A9B}"), ("chagurmukhi", "\u{0A1B}"),
        ("chbopomofo", "\u{3114}"), ("cheabkhasiancyrillic", "\u{04BD}"),
        ("checkmark", "\u{2713}"), ("checyrillic", "\u{0447}"),
        ("chedescenderabkhasiancyrillic", "\u{04BF}"), ("chedescendercyrillic", "\u{04B7}"),
        ("chedieresiscyrillic", "\u{04F5}"), ("cheharmenian", "\u{0573}"),
        ("chekhakassiancyrillic", "\u{04CC}"), ("cheverticalstrokecyrillic", "\u{04B9}"),
        ("chi", "\u{03C7}"), ("chieuchacirclekorean", "\u{3277}"),
        ("chieuchaparenkorean", "\u{3217}"), ("chieuchcirclekorean", "\u{3269}"),
        ("chieuchkorean", "\u{314A}"), ("chieuchparenkorean", "\u{3209}"),
        ("chochangthai", "\u{0E0A}"), ("chochanthai", "\u{0E08}"),
        ("chochingthai", "\u{0E09}"), ("chochoethai", "\u{0E0C}"), ("chook", "\u{0188}"),
        ("cieucacirclekorean", "\u{3276}"), ("cieucaparenkorean", "\u{3216}"),
        ("cieuccirclekorean", "\u{3268}"), ("cieuckorean", "\u{3148}"),
        ("cieucparenkorean", "\u{3208}"), ("cieucuparenkorean", "\u{321C}"),
        ("circle", "\u{25CB}"), ("circlemultiply", "\u{2297}"), ("circleot", "\u{2299}"),
        ("circleplus", "\u{2295}"), ("circlepostalmark", "\u{3036}"),
        ("circlewithlefthalfblack", "\u{25D0}"), ("circlewithrighthalfblack", "\u{25D1}"),
        ("circumflex", "\u{02C6}"), ("circumflexbelowcmb", "\u{032D}"),
        ("circumflexcmb", "\u{0302}"), ("clear", "\u{2327}"), ("clickalveolar", "\u{01C2}"),
        ("clickdental", "\u{01C0}"), ("clicklateral", "\u{01C1}"),
        ("clickretroflex", "\u{01C3}"), ("club", "\u{2663}"), ("clubsuitblack", "\u{2663}"),
        ("clubsuitwhite", "\u{2667}"), ("cmcubedsquare", "\u{33A4}"),
        ("cmonospace", "\u{FF43}"), ("cmsquaredsquare", "\u{33A0}"),
        ("coarmenian", "\u{0581}"), ("colon", ":"), ("colonmonetary", "\u{20A1}"),
        ("colonmonospace", "\u{FF1A}"), ("colonsign", "\u{20A1}"), ("colonsmall", "\u{FE55}"),
        ("colontriangularhalfmod", "\u{02D1}"), ("colontriangularmod", "\u{02D0}"),
        ("comma", ","), ("commaabovecmb", "\u{0313}"), ("commaaboverightcmb", "\u{0315}"),
        ("commaarabic", "\u{060C}"), ("commaarmenian", "\u{055D}"),
        ("commamonospace", "\u{FF0C}"), ("commareversedabovecmb", "\u{0314}"),
        ("commareversedmod", "\u{02BD}"), ("commasmall", "\u{FE50}"),
        ("commaturnedabovecmb", "\u{0312}"), ("commaturnedmod", "\u{02BB}"),
        ("compass", "\u{263C}"), ("congruent", "\u{2245}"), ("contourintegral", "\u{222E}"),
        ("control", "\u{2303}"), ("controlACK", "\u{0006}"), ("controlBEL", "\u{0007}"),
        ("controlBS", "\u{0008}"), ("controlCAN", "\u{0018}"), ("controlCR", "\u{000D}"),
        ("controlDC1", "\u{0011}"), ("controlDC2", "\u{0012}"), ("controlDC3", "\u{0013}"),
        ("controlDC4", "\u{0014}"), ("controlDEL", "\u{007F}"), ("controlDLE", "\u{0010}"),
        ("controlEM", "\u{0019}"), ("controlENQ", "\u{0005}"), ("controlEOT", "\u{0004}"),
        ("controlESC", "\u{001B}"), ("controlETB", "\u{0017}"), ("controlETX", "\u{0003}"),
        ("controlFF", "\u{000C}"), ("controlFS", "\u{001C}"), ("controlGS", "\u{001D}"),
        ("controlHT", "\u{0009}"), ("controlLF", "\u{000A}"), ("controlNAK", "\u{0015}"),
        ("controlRS", "\u{001E}"), ("controlSI", "\u{000F}"), ("controlSO", "\u{000E}"),
        ("controlSOT", "\u{0002}"), ("controlSTX", "\u{0001}"), ("controlSUB", "\u{001A}"),
        ("controlSYN", "\u{0016}"), ("controlUS", "\u{001F}"), ("controlVT", "\u{000B}"),
        ("copyright", "\u{00A9}"), ("cornerbracketleft", "\u{300C}"),
        ("cornerbracketlefthalfwidth", "\u{FF62}"), ("cornerbracketleftvertical", "\u{FE41}"),
        ("cornerbracketright", "\u{300D}"), ("cornerbracketrighthalfwidth", "\u{FF63}"),
        ("cornerbracketrightvertical", "\u{FE42}"), ("corporationsquare", "\u{337F}"),
        ("cosquare", "\u{33C7}"), ("coverkgsquare", "\u{33C6}"), ("cparen", "\u{249E}"),
        ("cruzeiro", "\u{20A2}"), ("cstretched", "\u{0297}"), ("curlyand", "\u{22CF}"),
        ("curlyor", "\u{22CE}"), ("currency", "\u{00A4}"), ("d", "d"),
        ("daarmenian", "\u{0564}"), ("dabengali", "\u{09A6}"), ("dadarabic", "\u{0636}"),
        ("dadeva", "\u{0926}"), ("dadfinalarabic", "\u{FEBE}"),
        ("dadinitialarabic", "\u{FEBF}"), ("dadmedialarabic", "\u{FEC0}"),
        ("dagesh", "\u{05BC}"), ("dageshhebrew", "\u{05BC}"), ("dagger", "\u{2020}"),
        ("daggerdbl", "\u{2021}"), ("dagujarati", "\u{0AA6}"), ("dagurmukhi", "\u{0A26}"),
        ("dahiragana", "\u{3060}"), ("dakatakana", "\u{30C0}"), ("dalarabic", "\u{062F}"),
        ("dalet", "\u{05D3}"), ("daletdagesh", "\u{FB33}"), ("daletdageshhebrew", "\u{FB33}"),
        ("dalethatafpatah", "\u{05D3}\u{05B2}"), ("dalethatafpatahhebrew", "\u{05D3}\u{05B2}"),
        ("dalethatafsegol", "\u{05D3}\u{05B1}"), ("dalethatafsegolhebrew", "\u{05D3}\u{05B1}"),
        ("dalethebrew", "\u{05D3}"), ("dalethiriq", "\u{05D3}\u{05B4}"),
        ("dalethiriqhebrew", "\u{05D3}\u{05B4}"), ("daletholam", "\u{05D3}\u{05B9}"),
        ("daletholamhebrew", "\u{05D3}\u{05B9}"), ("daletpatah", "\u{05D3}\u{05B7}"),
        ("daletpatahhebrew", "\u{05D3}\u{05B7}"), ("daletqamats", "\u{05D3}\u{05B8}"),
        ("daletqamatshebrew", "\u{05D3}\u{05B8}"), ("daletqubuts", "\u{05D3}\u{05BB}"),
        ("daletqubutshebrew", "\u{05D3}\u{05BB}"), ("daletsegol", "\u{05D3}\u{05B6}"),
        ("daletsegolhebrew", "\u{05D3}\u{05B6}"), ("daletsheva", "\u{05D3}\u{05B0}"),
        ("daletshevahebrew", "\u{05D3}\u{05B0}"), ("dalettsere", "\u{05D3}\u{05B5}"),
        ("dalettserehebrew", "\u{05D3}\u{05B5}"), ("dalfinalarabic", "\u{FEAA}"),
        ("dammaarabic", "\u{064F}"), ("dammalowarabic", "\u{064F}"),
        ("dammatanaltonearabic", "\u{064C}"), ("dammatanarabic", "\u{064C}"),
        ("danda", "\u{0964}"), ("dargahebrew", "\u{05A7}"), ("dargalefthebrew", "\u{05A7}"),
        ("dasiapneumatacyrilliccmb", "\u{0485}"), ("dblanglebracketleft", "\u{300A}"),
        ("dblanglebracketleftvertical", "\u{FE3D}"), ("dblanglebracketright", "\u{300B}"),
        ("dblanglebracketrightvertical", "\u{FE3E}"), ("dblarchinvertedbelowcmb", "\u{032B}"),
        ("dblarrowleft", "\u{21D4}"), ("dblarrowright", "\u{21D2}"), ("dbldanda", "\u{0965}"),
        ("dblgravecmb", "\u{030F}"), ("dblintegral", "\u{222C}"), ("dbllowline", "\u{2017}"),
        ("dbllowlinecmb", "\u{0333}"), ("dbloverlinecmb", "\u{033F}"),
        ("dblprimemod", "\u{02BA}"), ("dblverticalbar", "\u{2016}"),
        ("dblverticallineabovecmb", "\u{030E}"), ("dbopomofo", "\u{3109}"),
        ("dbsquare", "\u{33C8}"), ("dcaron", "\u{010F}"), ("dcedilla", "\u{1E11}"),
        ("dcircle", "\u{24D3}"), ("dcircumflexbelow", "\u{1E13}"), ("dcroat", "\u{0111}"),
        ("ddabengali", "\u{09A1}"), ("ddadeva", "\u{0921}"), ("ddagujarati", "\u{0AA1}"),
        ("ddagurmukhi", "\u{0A21}"), ("ddalarabic", "\u{0688}"),
        ("ddalfinalarabic", "\u{FB89}"), ("dddhadeva", "\u{095C}"),
        ("ddhabengali", "\u{09A2}"), ("ddhadeva", "\u{0922}"), ("ddhagujarati", "\u{0AA2}"),
        ("ddhagurmukhi", "\u{0A22}"), ("ddotaccent", "\u{1E0B}"), ("ddotbelow", "\u{1E0D}"),
        ("decimalseparatorarabic", "\u{066B}"), ("decimalseparatorpersian", "\u{066B}"),
        ("decyrillic", "\u{0434}"), ("degree", "\u{00B0}"), ("dehihebrew", "\u{05AD}"),
        ("dehiragana", "\u{3067}"), ("deicoptic", "\u{03EF}"), ("dekatakana", "\u{30C7}"),
        ("deleteleft", "\u{232B}"), ("deleteright", "\u{2326}"), ("delta", "\u{03B4}"),
        ("deltaturned", "\u{018D}"), ("denominatorminusonenumeratorbengali", "\u{09F8}"),
        ("dezh", "\u{02A4}"), ("dhabengali", "\u{09A7}"), ("dhadeva", "\u{0927}"),
        ("dhagujarati", "\u{0AA7}"), ("dhagurmukhi", "\u{0A27}"), ("dhook", "\u{0257}"),
        ("dialytikatonos", "\u{0385}"), ("dialytikatonoscmb", "\u{0344}"),
        ("diamond", "\u{2666}"), ("diamondsuitwhite", "\u{2662}"), ("dieresis", "\u{00A8}"),
        ("dieresisbelowcmb", "\u{0324}"), ("dieresiscmb", "\u{0308}"),
        ("dieresistonos", "\u{0385}"), ("dihiragana", "\u{3062}"), ("dikatakana", "\u{30C2}"),
        ("dittomark", "\u{3003}"), ("divide", "\u{00F7}"), ("divides", "\u{2223}"),
        ("divisionslash", "\u{2215}"), ("djecyrillic", "\u{0452}"), ("dkshade", "\u{2593}"),
        ("dlinebelow", "\u{1E0F}"), ("dlsquare", "\u{3397}"), ("dmacron", "\u{0111}"),
        ("dmonospace", "\u{FF44}"), ("dnblock", "\u{2584}"), ("dochadathai", "\u{0E0E}"),
        ("dodekthai", "\u{0E14}"), ("dohiragana", "\u{3069}"), ("dokatakana", "\u{30C9}"),
        ("dollar", "$"), ("dollarmonospace", "\u{FF04}"), ("dollarsmall", "\u{FE69}"),
        ("dong", "\u{20AB}"), ("dorusquare", "\u{3326}"), ("dotaccent", "\u{02D9}"),
        ("dotaccentcmb", "\u{0307}"), ("dotbelowcmb", "\u{0323}"),
        ("dotbelowcomb", "\u{0323}"), ("dotkatakana", "\u{30FB}"), ("dotlessi", "\u{0131}"),
        ("dotlessjstrokehook", "\u{0284}"), ("dotmath", "\u{22C5}"),
        ("dottedcircle", "\u{25CC}"), ("doubleyodpatah", "\u{FB1F}"),
        ("doubleyodpatahhebrew", "\u{FB1F}"), ("downtackbelowcmb", "\u{031E}"),
        ("downtackmod", "\u{02D5}"), ("dparen", "\u{249F}"), ("dtail", "\u{0256}"),
        ("dtopbar", "\u{018C}"), ("duhiragana", "\u{3065}"), ("dukatakana", "\u{30C5}"),
        ("dz", "\u{01F3}"), ("dzaltone", "\u{02A3}"), ("dzcaron", "\u{01C6}"),
        ("dzcurl", "\u{02A5}"), ("dzeabkhasiancyrillic", "\u{04E1}"),
        ("dzecyrillic", "\u{0455}"), ("dzhecyrillic", "\u{045F}"), ("e", "e"),
        ("eacute", "\u{00E9}"), ("earth", "\u{2641}"), ("ebengali", "\u{098F}"),
        ("ebopomofo", "\u{311C}"), ("ebreve", "\u{0115}"), ("ecandradeva", "\u{090D}"),
        ("ecandragujarati", "\u{0A8D}"), ("ecandravowelsigndeva", "\u{0945}"),
        ("ecandravowelsigngujarati", "\u{0AC5}"), ("ecaron", "\u{011B}"),
        ("ecedillabreve", "\u{1E1D}"), ("echarmenian", "\u{0565}"),
        ("echyiwnarmenian", "\u{0587}"), ("ecircle", "\u{24D4}"), ("ecircumflex", "\u{00EA}"),
        ("ecircumflexacute", "\u{1EBF}"), ("ecircumflexbelow", "\u{1E19}"),
        ("ecircumflexdotbelow", "\u{1EC7}"), ("ecircumflexgrave", "\u{1EC1}"),
        ("ecircumflexhookabove", "\u{1EC3}"), ("ecircumflextilde", "\u{1EC5}"),
        ("ecyrillic", "\u{0454}"), ("edblgrave", "\u{0205}"), ("edeva", "\u{090F}"),
        ("edieresis", "\u{00EB}"), ("edot", "\u{0117}"), ("edotaccent", "\u{0117}"),
        ("edotbelow", "\u{1EB9}"), ("eegurmukhi", "\u{0A0F}"), ("eematragurmukhi", "\u{0A47}"),
        ("efcyrillic", "\u{0444}"), ("egrave", "\u{00E8}"), ("egujarati", "\u{0A8F}"),
        ("eharmenian", "\u{0567}"), ("ehbopomofo", "\u{311D}"), ("ehiragana", "\u{3048}"),
        ("ehookabove", "\u{1EBB}"), ("eibopomofo", "\u{311F}"), ("eight", "8"),
        ("eightarabic", "\u{0668}"), ("eightbengali", "\u{09EE}"), ("eightcircle", "\u{2467}"),
        ("eightcircleinversesansserif", "\u{2791}"), ("eightdeva", "\u{096E}"),
        ("eighteencircle", "\u{2471}"), ("eighteenparen", "\u{2485}"),
        ("eighteenperiod", "\u{2499}"), ("eightgujarati", "\u{0AEE}"),
        ("eightgurmukhi", "\u{0A6E}"), ("eighthackarabic", "\u{0668}"),
        ("eighthangzhou", "\u{3028}"), ("eighthnotebeamed", "\u{266B}"),
        ("eightideographicparen", "\u{3227}"), ("eightinferior", "\u{2088}"),
        ("eightmonospace", "\u{FF18}"), ("eightparen", "\u{247B}"),
        ("eightperiod", "\u{248F}"), ("eightpersian", "\u{06F8}"), ("eightroman", "\u{2177}"),
        ("eightsuperior", "\u{2078}"), ("eightthai", "\u{0E58}"),
        ("einvertedbreve", "\u{0207}"), ("eiotifiedcyrillic", "\u{0465}"),
        ("ekatakana", "\u{30A8}"), ("ekatakanahalfwidth", "\u{FF74}"),
        ("ekonkargurmukhi", "\u{0A74}"), ("ekorean", "\u{3154}"), ("elcyrillic", "\u{043B}"),
        ("element", "\u{2208}"), ("elevencircle", "\u{246A}"), ("elevenparen", "\u{247E}"),
        ("elevenperiod", "\u{2492}"), ("elevenroman", "\u{217A}"), ("ellipsis", "\u{2026}"),
        ("ellipsisvertical", "\u{22EE}"), ("emacron", "\u{0113}"),
        ("emacronacute", "\u{1E17}"), ("emacrongrave", "\u{1E15}"), ("emcyrillic", "\u{043C}"),
        ("emdash", "\u{2014}"), ("emdashvertical", "\u{FE31}"), ("emonospace", "\u{FF45}"),
        ("emphasismarkarmenian", "\u{055B}"), ("emptyset", "\u{2205}"),
        ("enbopomofo", "\u{3123}"), ("encyrillic", "\u{043D}"), ("endash", "\u{2013}"),
        ("endashvertical", "\u{FE32}"), ("endescendercyrillic", "\u{04A3}"),
        ("eng", "\u{014B}"), ("engbopomofo", "\u{3125}"), ("enghecyrillic", "\u{04A5}"),
        ("enhookcyrillic", "\u{04C8}"), ("enspace", "\u{2002}"), ("eogonek", "\u{0119}"),
        ("eokorean", "\u{3153}"), ("eopen", "\u{025B}"), ("eopenclosed", "\u{029A}"),
        ("eopenreversed", "\u{025C}"), ("eopenreversedclosed", "\u{025E}"),
        ("eopenreversedhook", "\u{025D}"), ("eparen", "\u{24A0}"), ("epsilon", "\u{03B5}"),
        ("epsilontonos", "\u{03AD}"), ("equal", "="), ("equalmonospace", "\u{FF1D}"),
        ("equalsmall", "\u{FE66}"), ("equalsuperior", "\u{207C}"), ("equivalence", "\u{2261}"),
        ("erbopomofo", "\u{3126}"), ("ercyrillic", "\u{0440}"), ("ereversed", "\u{0258}"),
        ("ereversedcyrillic", "\u{044D}"), ("escyrillic", "\u{0441}"),
        ("esdescendercyrillic", "\u{04AB}"), ("esh", "\u{0283}"), ("eshcurl", "\u{0286}"),
        ("eshortdeva", "\u{090E}"), ("eshortvowelsigndeva", "\u{0946}"),
        ("eshreversedloop", "\u{01AA}"), ("eshsquatreversed", "\u{0285}"),
        ("esmallhiragana", "\u{3047}"), ("esmallkatakana", "\u{30A7}"),
        ("esmallkatakanahalfwidth", "\u{FF6A}"), ("estimated", "\u{212E}"),
        ("eta", "\u{03B7}"), ("etarmenian", "\u{0568}"), ("etatonos", "\u{03AE}"),
        ("eth", "\u{00F0}"), ("etilde", "\u{1EBD}"), ("etildebelow", "\u{1E1B}"),
        ("etnahtafoukhhebrew", "\u{0591}"), ("etnahtafoukhlefthebrew", "\u{0591}"),
        ("etnahtahebrew", "\u{0591}"), ("etnahtalefthebrew", "\u{0591}"),
        ("eturned", "\u{01DD}"), ("eukorean", "\u{3161}"), ("euro", "\u{20AC}"),
        ("evowelsignbengali", "\u{09C7}"), ("evowelsigndeva", "\u{0947}"),
        ("evowelsigngujarati", "\u{0AC7}"), ("exclam", "!"), ("exclamarmenian", "\u{055C}"),
        ("exclamdbl", "\u{203C}"), ("exclamdown", "\u{00A1}"), ("exclammonospace", "\u{FF01}"),
        ("existential", "\u{2203}"), ("ezh", "\u{0292}"), ("ezhcaron", "\u{01EF}"),
        ("ezhcurl", "\u{0293}"), ("ezhreversed", "\u{01B9}"), ("ezhtail", "\u{01BA}"),
        ("f", "f"), ("fadeva", "\u{095E}"), ("fagurmukhi", "\u{0A5E}"),
        ("fahrenheit", "\u{2109}"), ("fathaarabic", "\u{064E}"),
        ("fathalowarabic", "\u{064E}"), ("fathatanarabic", "\u{064B}"),
        ("fbopomofo", "\u{3108}"), ("fcircle", "\u{24D5}"), ("fdotaccent", "\u{1E1F}"),
        ("feharabic", "\u{0641}"), ("feharmenian", "\u{0586}"), ("fehfinalarabic", "\u{FED2}"),
        ("fehinitialarabic", "\u{FED3}"), ("fehmedialarabic", "\u{FED4}"),
        ("feicoptic", "\u{03E5}"), ("female", "\u{2640}"), ("ff", "\u{FB00}"),
        ("ffi", "\u{FB03}"), ("ffl", "\u{FB04}"), ("fi", "\u{FB01}"),
        ("fifteencircle", "\u{246E}"), ("fifteenparen", "\u{2482}"),
        ("fifteenperiod", "\u{2496}"), ("figuredash", "\u{2012}"), ("filledbox", "\u{25A0}"),
        ("filledrect", "\u{25AC}"), ("finalkaf", "\u{05DA}"), ("finalkafdagesh", "\u{FB3A}"),
        ("finalkafdageshhebrew", "\u{FB3A}"), ("finalkafhebrew", "\u{05DA}"),
        ("finalkafqamats", "\u{05DA}\u{05B8}"), ("finalkafqamatshebrew", "\u{05DA}\u{05B8}"),
        ("finalkafsheva", "\u{05DA}\u{05B0}"), ("finalkafshevahebrew", "\u{05DA}\u{05B0}"),
        ("finalmem", "\u{05DD}"), ("finalmemhebrew", "\u{05DD}"), ("finalnun", "\u{05DF}"),
        ("finalnunhebrew", "\u{05DF}"), ("finalpe", "\u{05E3}"), ("finalpehebrew", "\u{05E3}"),
        ("finaltsadi", "\u{05E5}"), ("finaltsadihebrew", "\u{05E5}"),
        ("firsttonechinese", "\u{02C9}"), ("fisheye", "\u{25C9}"),
        ("fitacyrillic", "\u{0473}"), ("five", "5"), ("fivearabic", "\u{0665}"),
        ("fivebengali", "\u{09EB}"), ("fivecircle", "\u{2464}"),
        ("fivecircleinversesansserif", "\u{278E}"), ("fivedeva", "\u{096B}"),
        ("fiveeighths", "\u{215D}"), ("fivegujarati", "\u{0AEB}"),
        ("fivegurmukhi", "\u{0A6B}"), ("fivehackarabic", "\u{0665}"),
        ("fivehangzhou", "\u{3025}"), ("fiveideographicparen", "\u{3224}"),
        ("fiveinferior", "\u{2085}"), ("fivemonospace", "\u{FF15}"), ("fiveparen", "\u{2478}"),
        ("fiveperiod", "\u{248C}"), ("fivepersian", "\u{06F5}"), ("fiveroman", "\u{2174}"),
        ("fivesuperior", "\u{2075}"), ("fivethai", "\u{0E55}"), ("fl", "\u{FB02}"),
        ("florin", "\u{0192}"), ("fmonospace", "\u{FF46}"), ("fmsquare", "\u{3399}"),
        ("fofanthai", "\u{0E1F}"), ("fofathai", "\u{0E1D}"), ("fongmanthai", "\u{0E4F}"),
        ("forall", "\u{2200}"), ("four", "4"), ("fourarabic", "\u{0664}"),
        ("fourbengali", "\u{09EA}"), ("fourcircle", "\u{2463}"),
        ("fourcircleinversesansserif", "\u{278D}"), ("fourdeva", "\u{096A}"),
        ("fourgujarati", "\u{0AEA}"), ("fourgurmukhi", "\u{0A6A}"),
        ("fourhackarabic", "\u{0664}"), ("fourhangzhou", "\u{3024}"),
        ("fourideographicparen", "\u{3223}"), ("fourinferior", "\u{2084}"),
        ("fourmonospace", "\u{FF14}"), ("fournumeratorbengali", "\u{09F7}"),
        ("fourparen", "\u{2477}"), ("fourperiod", "\u{248B}"), ("fourpersian", "\u{06F4}"),
        ("fourroman", "\u{2173}"), ("foursuperior", "\u{2074}"),
        ("fourteencircle", "\u{246D}"), ("fourteenparen", "\u{2481}"),
        ("fourteenperiod", "\u{2495}"), ("fourthai", "\u{0E54}"),
        ("fourthtonechinese", "\u{02CB}"), ("fparen", "\u{24A1}"), ("fraction", "\u{2044}"),
        ("franc", "\u{20A3}"), ("g", "g"), ("gabengali", "\u{0997}"), ("gacute", "\u{01F5}"),
        ("gadeva", "\u{0917}"), ("gafarabic", "\u{06AF}"), ("gaffinalarabic", "\u{FB93}"),
        ("gafinitialarabic", "\u{FB94}"), ("gafmedialarabic", "\u{FB95}"),
        ("gagujarati", "\u{0A97}"), ("gagurmukhi", "\u{0A17}"), ("gahiragana", "\u{304C}"),
        ("gakatakana", "\u{30AC}"), ("gamma", "\u{03B3}"), ("gammalatinsmall", "\u{0263}"),
        ("gammasuperior", "\u{02E0}"), ("gangiacoptic", "\u{03EB}"), ("gbopomofo", "\u{310D}"),
        ("gbreve", "\u{011F}"), ("gcaron", "\u{01E7}"), ("gcedilla", "\u{0123}"),
        ("gcircle", "\u{24D6}"), ("gcircumflex", "\u{011D}"), ("gcommaaccent", "\u{0123}"),
        ("gdot", "\u{0121}"), ("gdotaccent", "\u{0121}"), ("gecyrillic", "\u{0433}"),
        ("gehiragana", "\u{3052}"), ("gekatakana", "\u{30B2}"),
        ("geometricallyequal", "\u{2251}"), ("gereshaccenthebrew", "\u{059C}"),
        ("gereshhebrew", "\u{05F3}"), ("gereshmuqdamhebrew", "\u{059D}"),
        ("germandbls", "\u{00DF}"), ("gershayimaccenthebrew", "\u{059E}"),
        ("gershayimhebrew", "\u{05F4}"), ("getamark", "\u{3013}"), ("ghabengali", "\u{0998}"),
        ("ghadarmenian", "\u{0572}"), ("ghadeva", "\u{0918}"), ("ghagujarati", "\u{0A98}"),
        ("ghagurmukhi", "\u{0A18}"), ("ghainarabic", "\u{063A}"),
        ("ghainfinalarabic", "\u{FECE}"), ("ghaininitialarabic", "\u{FECF}"),
        ("ghainmedialarabic", "\u{FED0}"), ("ghemiddlehookcyrillic", "\u{0495}"),
        ("ghestrokecyrillic", "\u{0493}"), ("gheupturncyrillic", "\u{0491}"),
        ("ghhadeva", "\u{095A}"), ("ghhagurmukhi", "\u{0A5A}"), ("ghook", "\u{0260}"),
        ("ghzsquare", "\u{3393}"), ("gihiragana", "\u{304E}"), ("gikatakana", "\u{30AE}"),
        ("gimarmenian", "\u{0563}"), ("gimel", "\u{05D2}"), ("gimeldagesh", "\u{FB32}"),
        ("gimeldageshhebrew", "\u{FB32}"), ("gimelhebrew", "\u{05D2}"),
        ("gjecyrillic", "\u{0453}"), ("glottalinvertedstroke", "\u{01BE}"),
        ("glottalstop", "\u{0294}"), ("glottalstopinverted", "\u{0296}"),
        ("glottalstopmod", "\u{02C0}"), ("glottalstopreversed", "\u{0295}"),
        ("glottalstopreversedmod", "\u{02C1}"), ("glottalstopreversedsuperior", "\u{02E4}"),
        ("glottalstopstroke", "\u{02A1}"), ("glottalstopstrokereversed", "\u{02A2}"),
        ("gmacron", "\u{1E21}"), ("gmonospace", "\u{FF47}"), ("gohiragana", "\u{3054}"),
        ("gokatakana", "\u{30B4}"), ("gparen", "\u{24A2}"), ("gpasquare", "\u{33AC}"),
        ("gradient", "\u{2207}"), ("grave", "`"), ("gravebelowcmb", "\u{0316}"),
        ("gravecmb", "\u{0300}"), ("gravecomb", "\u{0300}"), ("gravedeva", "\u{0953}"),
        ("gravelowmod", "\u{02CE}"), ("gravemonospace", "\u{FF40}"),
        ("gravetonecmb", "\u{0340}"), ("greater", ">"), ("greaterequal", "\u{2265}"),
        ("greaterequalorless", "\u{22DB}"), ("greatermonospace", "\u{FF1E}"),
        ("greaterorequivalent", "\u{2273}"), ("greaterorless", "\u{2277}"),
        ("greateroverequal", "\u{2267}"), ("greatersmall", "\u{FE65}"),
        ("gscript", "\u{0261}"), ("gstroke", "\u{01E5}"), ("guhiragana", "\u{3050}"),
        ("guillemotleft", "\u{00AB}"), ("guillemotright", "\u{00BB}"),
        ("guilsinglleft", "\u{2039}"), ("guilsinglright", "\u{203A}"),
        ("gukatakana", "\u{30B0}"), ("guramusquare", "\u{3318}"), ("gysquare", "\u{33C9}"),
        ("h", "h"), ("haabkhasiancyrillic", "\u{04A9}"), ("haaltonearabic", "\u{06C1}"),
        ("habengali", "\u{09B9}"), ("hadescendercyrillic", "\u{04B3}"), ("hadeva", "\u{0939}"),
        ("hagujarati", "\u{0AB9}"), ("hagurmukhi", "\u{0A39}"), ("haharabic", "\u{062D}"),
        ("hahfinalarabic", "\u{FEA2}"), ("hahinitialarabic", "\u{FEA3}"),
        ("hahiragana", "\u{306F}"), ("hahmedialarabic", "\u{FEA4}"),
        ("haitusquare", "\u{332A}"), ("hakatakana", "\u{30CF}"),
        ("hakatakanahalfwidth", "\u{FF8A}"), ("halantgurmukhi", "\u{0A4D}"),
        ("hamzaarabic", "\u{0621}"), ("hamzadammaarabic", "\u{0621}\u{064F}"),
        ("hamzadammatanarabic", "\u{0621}\u{064C}"), ("hamzafathaarabic", "\u{0621}\u{064E}"),
        ("hamzafathatanarabic", "\u{0621}\u{064B}"), ("hamzalowarabic", "\u{0621}"),
        ("hamzalowkasraarabic", "\u{0621}\u{0650}"),
        ("hamzalowkasratanarabic", "\u{0621}\u{064D}"),
        ("hamzasukunarabic", "\u{0621}\u{0652}"), ("hangulfiller", "\u{3164}"),
        ("hardsigncyrillic", "\u{044A}"), ("harpoonleftbarbup", "\u{21BC}"),
        ("harpoonrightbarbup", "\u{21C0}"), ("hasquare", "\u{33CA}"),
        ("hatafpatah", "\u{05B2}"), ("hatafpatah16", "\u{05B2}"), ("hatafpatah23", "\u{05B2}"),
        ("hatafpatah2f", "\u{05B2}"), ("hatafpatahhebrew", "\u{05B2}"),
        ("hatafpatahnarrowhebrew", "\u{05B2}"), ("hatafpatahquarterhebrew", "\u{05B2}"),
        ("hatafpatahwidehebrew", "\u{05B2}"), ("hatafqamats", "\u{05B3}"),
        ("hatafqamats1b", "\u{05B3}"), ("hatafqamats28", "\u{05B3}"),
        ("hatafqamats34", "\u{05B3}"), ("hatafqamatshebrew", "\u{05B3}"),
        ("hatafqamatsnarrowhebrew", "\u{05B3}"), ("hatafqamatsquarterhebrew", "\u{05B3}"),
        ("hatafqamatswidehebrew", "\u{05B3}"), ("hatafsegol", "\u{05B1}"),
        ("hatafsegol17", "\u{05B1}"), ("hatafsegol24", "\u{05B1}"),
        ("hatafsegol30", "\u{05B1}"), ("hatafsegolhebrew", "\u{05B1}"),
        ("hatafsegolnarrowhebrew", "\u{05B1}"), ("hatafsegolquarterhebrew", "\u{05B1}"),
        ("hatafsegolwidehebrew", "\u{05B1}"), ("hbar", "\u{0127}"), ("hbopomofo", "\u{310F}"),
        ("hbrevebelow", "\u{1E2B}"), ("hcedilla", "\u{1E29}"), ("hcircle", "\u{24D7}"),
        ("hcircumflex", "\u{0125}"), ("hdieresis", "\u{1E27}"), ("hdotaccent", "\u{1E23}"),
        ("hdotbelow", "\u{1E25}"), ("he", "\u{05D4}"), ("heart", "\u{2665}"),
        ("heartsuitblack", "\u{2665}"), ("heartsuitwhite", "\u{2661}"),
        ("hedagesh", "\u{FB34}"), ("hedageshhebrew", "\u{FB34}"),
        ("hehaltonearabic", "\u{06C1}"), ("heharabic", "\u{0647}"), ("hehebrew", "\u{05D4}"),
        ("hehfinalaltonearabic", "\u{FBA7}"), ("hehfinalalttwoarabic", "\u{FEEA}"),
        ("hehfinalarabic", "\u{FEEA}"), ("hehhamzaabovefinalarabic", "\u{FBA5}"),
        ("hehhamzaaboveisolatedarabic", "\u{FBA4}"), ("hehinitialaltonearabic", "\u{FBA8}"),
        ("hehinitialarabic", "\u{FEEB}"), ("hehiragana", "\u{3078}"),
        ("hehmedialaltonearabic", "\u{FBA9}"), ("hehmedialarabic", "\u{FEEC}"),
        ("heiseierasquare", "\u{337B}"), ("hekatakana", "\u{30D8}"),
        ("hekatakanahalfwidth", "\u{FF8D}"), ("hekutaarusquare", "\u{3336}"),
        ("henghook", "\u{0267}"), ("herutusquare", "\u{3339}"), ("het", "\u{05D7}"),
        ("hethebrew", "\u{05D7}"), ("hhook", "\u{0266}"), ("hhooksuperior", "\u{02B1}"),
        ("hieuhacirclekorean", "\u{327B}"), ("hieuhaparenkorean", "\u{321B}"),
        ("hieuhcirclekorean", "\u{326D}"), ("hieuhkorean", "\u{314E}"),
        ("hieuhparenkorean", "\u{320D}"), ("hihiragana", "\u{3072}"),
        ("hikatakana", "\u{30D2}"), ("hikatakanahalfwidth", "\u{FF8B}"), ("hiriq", "\u{05B4}"),
        ("hiriq14", "\u{05B4}"), ("hiriq21", "\u{05B4}"), ("hiriq2d", "\u{05B4}"),
        ("hiriqhebrew", "\u{05B4}"), ("hiriqnarrowhebrew", "\u{05B4}"),
        ("hiriqquarterhebrew", "\u{05B4}"), ("hiriqwidehebrew", "\u{05B4}"),
        ("hlinebelow", "\u{1E96}"), ("hmonospace", "\u{FF48}"), ("hoarmenian", "\u{0570}"),
        ("hohipthai", "\u{0E2B}"), ("hohiragana", "\u{307B}"), ("hokatakana", "\u{30DB}"),
        ("hokatakanahalfwidth", "\u{FF8E}"), ("holam", "\u{05B9}"), ("holam19", "\u{05B9}"),
        ("holam26", "\u{05B9}"), ("holam32", "\u{05B9}"), ("holamhebrew", "\u{05B9}"),
        ("holamnarrowhebrew", "\u{05B9}"), ("holamquarterhebrew", "\u{05B9}"),
        ("holamwidehebrew", "\u{05B9}"), ("honokhukthai", "\u{0E2E}"),
        ("hookabovecomb", "\u{0309}"), ("hookcmb", "\u{0309}"),
        ("hookpalatalizedbelowcmb", "\u{0321}"), ("hookretroflexbelowcmb", "\u{0322}"),
        ("hoonsquare", "\u{3342}"), ("horicoptic", "\u{03E9}"), ("horizontalbar", "\u{2015}"),
        ("horncmb", "\u{031B}"), ("hotsprings", "\u{2668}"), ("house", "\u{2302}"),
        ("hparen", "\u{24A3}"), ("hsuperior", "\u{02B0}"), ("hturned", "\u{0265}"),
        ("huhiragana", "\u{3075}"), ("huiitosquare", "\u{3333}"), ("hukatakana", "\u{30D5}"),
        ("hukatakanahalfwidth", "\u{FF8C}"), ("hungarumlaut", "\u{02DD}"),
        ("hungarumlautcmb", "\u{030B}"), ("hv", "\u{0195}"), ("hyphen", "-"),
        ("hyphenmonospace", "\u{FF0D}"), ("hyphensmall", "\u{FE63}"),
        ("hyphentwo", "\u{2010}"), ("i", "i"), ("iacute", "\u{00ED}"),
        ("iacyrillic", "\u{044F}"), ("ibengali", "\u{0987}"), ("ibopomofo", "\u{3127}"),
        ("ibreve", "\u{012D}"), ("icaron", "\u{01D0}"), ("icircle", "\u{24D8}"),
        ("icircumflex", "\u{00EE}"), ("icyrillic", "\u{0456}"), ("idblgrave", "\u{0209}"),
        ("ideographearthcircle", "\u{328F}"), ("ideographfirecircle", "\u{328B}"),
        ("ideographicallianceparen", "\u{323F}"), ("ideographiccallparen", "\u{323A}"),
        ("ideographiccentrecircle", "\u{32A5}"), ("ideographicclose", "\u{3006}"),
        ("ideographiccomma", "\u{3001}"), ("ideographiccommaleft", "\u{FF64}"),
        ("ideographiccongratulationparen", "\u{3237}"),
        ("ideographiccorrectcircle", "\u{32A3}"), ("ideographicearthparen", "\u{322F}"),
        ("ideographicenterpriseparen", "\u{323D}"), ("ideographicexcellentcircle", "\u{329D}"),
        ("ideographicfestivalparen", "\u{3240}"), ("ideographicfinancialcircle", "\u{3296}"),
        ("ideographicfinancialparen", "\u{3236}"), ("ideographicfireparen", "\u{322B}"),
        ("ideographichaveparen", "\u{3232}"), ("ideographichighcircle", "\u{32A4}"),
        ("ideographiciterationmark", "\u{3005}"), ("ideographiclaborcircle", "\u{3298}"),
        ("ideographiclaborparen", "\u{3238}"), ("ideographicleftcircle", "\u{32A7}"),
        ("ideographiclowcircle", "\u{32A6}"), ("ideographicmedicinecircle", "\u{32A9}"),
        ("ideographicmetalparen", "\u{322E}"), ("ideographicmoonparen", "\u{322A}"),
        ("ideographicnameparen", "\u{3234}"), ("ideographicperiod", "\u{3002}"),
        ("ideographicprintcircle", "\u{329E}"), ("ideographicreachparen", "\u{3243}"),
        ("ideographicrepresentparen", "\u{3239}"), ("ideographicresourceparen", "\u{323E}"),
        ("ideographicrightcircle", "\u{32A8}"), ("ideographicsecretcircle", "\u{3299}"),
        ("ideographicselfparen", "\u{3242}"), ("ideographicsocietyparen", "\u{3233}"),
        ("ideographicspace", "\u{3000}"), ("ideographicspecialparen", "\u{3235}"),
        ("ideographicstockparen", "\u{3231}"), ("ideographicstudyparen", "\u{323B}"),
        ("ideographicsunparen", "\u{3230}"), ("ideographicsuperviseparen", "\u{323C}"),
        ("ideographicwaterparen", "\u{322C}"), ("ideographicwoodparen", "\u{322D}"),
        ("ideographiczero", "\u{3007}"), ("ideographmetalcircle", "\u{328E}"),
        ("ideographmooncircle", "\u{328A}"), ("ideographnamecircle", "\u{3294}"),
        ("ideographsuncircle", "\u{3290}"), ("ideographwatercircle", "\u{328C}"),
        ("ideographwoodcircle", "\u{328D}"), ("ideva", "\u{0907}"), ("idieresis", "\u{00EF}"),
        ("idieresisacute", "\u{1E2F}"), ("idieresiscyrillic", "\u{04E5}"),
        ("idotbelow", "\u{1ECB}"), ("iebrevecyrillic", "\u{04D7}"), ("iecyrillic", "\u{0435}"),
        ("ieungacirclekorean", "\u{3275}"), ("ieungaparenkorean", "\u{3215}"),
        ("ieungcirclekorean", "\u{3267}"), ("ieungkorean", "\u{3147}"),
        ("ieungparenkorean", "\u{3207}"), ("igrave", "\u{00EC}"), ("igujarati", "\u{0A87}"),
        ("igurmukhi", "\u{0A07}"), ("ihiragana", "\u{3044}"), ("ihookabove", "\u{1EC9}"),
        ("iibengali", "\u{0988}"), ("iicyrillic", "\u{0438}"), ("iideva", "\u{0908}"),
        ("iigujarati", "\u{0A88}"), ("iigurmukhi", "\u{0A08}"),
        ("iimatragurmukhi", "\u{0A40}"), ("iinvertedbreve", "\u{020B}"),
        ("iishortcyrillic", "\u{0439}"), ("iivowelsignbengali", "\u{09C0}"),
        ("iivowelsigndeva", "\u{0940}"), ("iivowelsigngujarati", "\u{0AC0}"),
        ("ij", "\u{0133}"), ("ikatakana", "\u{30A4}"), ("ikatakanahalfwidth", "\u{FF72}"),
        ("ikorean", "\u{3163}"), ("ilde", "\u{02DC}"), ("iluyhebrew", "\u{05AC}"),
        ("imacron", "\u{012B}"), ("imacroncyrillic", "\u{04E3}"),
        ("imageorapproximatelyequal", "\u{2253}"), ("imatragurmukhi", "\u{0A3F}"),
        ("imonospace", "\u{FF49}"), ("increment", "\u{2206}"), ("infinity", "\u{221E}"),
        ("iniarmenian", "\u{056B}"), ("integral", "\u{222B}"), ("integralbottom", "\u{2321}"),
        ("integralbt", "\u{2321}"), ("integraltop", "\u{2320}"), ("integraltp", "\u{2320}"),
        ("intersection", "\u{2229}"), ("intisquare", "\u{3305}"), ("invbullet", "\u{25D8}"),
        ("invcircle", "\u{25D9}"), ("invsmileface", "\u{263B}"), ("iocyrillic", "\u{0451}"),
        ("iogonek", "\u{012F}"), ("iota", "\u{03B9}"), ("iotadieresis", "\u{03CA}"),
        ("iotadieresistonos", "\u{0390}"), ("iotalatin", "\u{0269}"),
        ("iotatonos", "\u{03AF}"), ("iparen", "\u{24A4}"), ("irigurmukhi", "\u{0A72}"),
        ("ismallhiragana", "\u{3043}"), ("ismallkatakana", "\u{30A3}"),
        ("ismallkatakanahalfwidth", "\u{FF68}"), ("issharbengali", "\u{09FA}"),
        ("istroke", "\u{0268}"), ("iterationhiragana", "\u{309D}"),
        ("iterationkatakana", "\u{30FD}"), ("itilde", "\u{0129}"), ("itildebelow", "\u{1E2D}"),
        ("iubopomofo", "\u{3129}"), ("iucyrillic", "\u{044E}"),
        ("ivowelsignbengali", "\u{09BF}"), ("ivowelsigndeva", "\u{093F}"),
        ("ivowelsigngujarati", "\u{0ABF}"), ("izhitsacyrillic", "\u{0475}"),
        ("izhitsadblgravecyrillic", "\u{0477}"), ("j", "j"), ("jaarmenian", "\u{0571}"),
        ("jabengali", "\u{099C}"), ("jadeva", "\u{091C}"), ("jagujarati", "\u{0A9C}"),
        ("jagurmukhi", "\u{0A1C}"), ("jbopomofo", "\u{3110}"), ("jcaron", "\u{01F0}"),
        ("jcircle", "\u{24D9}"), ("jcircumflex", "\u{0135}"), ("jcrossedtail", "\u{029D}"),
        ("jdotlessstroke", "\u{025F}"), ("jecyrillic", "\u{0458}"), ("jeemarabic", "\u{062C}"),
        ("jeemfinalarabic", "\u{FE9E}"), ("jeeminitialarabic", "\u{FE9F}"),
        ("jeemmedialarabic", "\u{FEA0}"), ("jeharabic", "\u{0698}"),
        ("jehfinalarabic", "\u{FB8B}"), ("jhabengali", "\u{099D}"), ("jhadeva", "\u{091D}"),
        ("jhagujarati", "\u{0A9D}"), ("jhagurmukhi", "\u{0A1D}"), ("jheharmenian", "\u{057B}"),
        ("jis", "\u{3004}"), ("jmonospace", "\u{FF4A}"), ("jparen", "\u{24A5}"),
        ("jsuperior", "\u{02B2}"), ("k", "k"), ("kabashkircyrillic", "\u{04A1}"),
        ("kabengali", "\u{0995}"), ("kacute", "\u{1E31}"), ("kacyrillic", "\u{043A}"),
        ("kadescendercyrillic", "\u{049B}"), ("kadeva", "\u{0915}"), ("kaf", "\u{05DB}"),
        ("kafarabic", "\u{0643}"), ("kafdagesh", "\u{FB3B}"), ("kafdageshhebrew", "\u{FB3B}"),
        ("kaffinalarabic", "\u{FEDA}"), ("kafhebrew", "\u{05DB}"),
        ("kafinitialarabic", "\u{FEDB}"), ("kafmedialarabic", "\u{FEDC}"),
        ("kafrafehebrew", "\u{FB4D}"), ("kagujarati", "\u{0A95}"), ("kagurmukhi", "\u{0A15}"),
        ("kahiragana", "\u{304B}"), ("kahookcyrillic", "\u{04C4}"), ("kakatakana", "\u{30AB}"),
        ("kakatakanahalfwidth", "\u{FF76}"), ("kappa", "\u{03BA}"),
        ("kappasymbolgreek", "\u{03F0}"), ("kapyeounmieumkorean", "\u{3171}"),
        ("kapyeounphieuphkorean", "\u{3184}"), ("kapyeounpieupkorean", "\u{3178}"),
        ("kapyeounssangpieupkorean", "\u{3179}"), ("karoriisquare", "\u{330D}"),
        ("kashidaautoarabic", "\u{0640}"), ("kashidaautonosidebearingarabic", "\u{0640}"),
        ("kasmallkatakana", "\u{30F5}"), ("kasquare", "\u{3384}"), ("kasraarabic", "\u{0650}"),
        ("kasratanarabic", "\u{064D}"), ("kastrokecyrillic", "\u{049F}"),
        ("katahiraprolongmarkhalfwidth", "\u{FF70}"), ("kaverticalstrokecyrillic", "\u{049D}"),
        ("kbopomofo", "\u{310E}"), ("kcalsquare", "\u{3389}"), ("kcaron", "\u{01E9}"),
        ("kcedilla", "\u{0137}"), ("kcircle", "\u{24DA}"), ("kcommaaccent", "\u{0137}"),
        ("kdotbelow", "\u{1E33}"), ("keharmenian", "\u{0584}"), ("kehiragana", "\u{3051}"),
        ("kekatakana", "\u{30B1}"), ("kekatakanahalfwidth", "\u{FF79}"),
        ("kenarmenian", "\u{056F}"), ("kesmallkatakana", "\u{30F6}"),
        ("kgreenlandic", "\u{0138}"), ("khabengali", "\u{0996}"), ("khacyrillic", "\u{0445}"),
        ("khadeva", "\u{0916}"), ("khagujarati", "\u{0A96}"), ("khagurmukhi", "\u{0A16}"),
        ("khaharabic", "\u{062E}"), ("khahfinalarabic", "\u{FEA6}"),
        ("khahinitialarabic", "\u{FEA7}"), ("khahmedialarabic", "\u{FEA8}"),
        ("kheicoptic", "\u{03E7}"), ("khhadeva", "\u{0959}"), ("khhagurmukhi", "\u{0A59}"),
        ("khieukhacirclekorean", "\u{3278}"), ("khieukhaparenkorean", "\u{3218}"),
        ("khieukhcirclekorean", "\u{326A}"), ("khieukhkorean", "\u{314B}"),
        ("khieukhparenkorean", "\u{320A}"), ("khokhaithai", "\u{0E02}"),
        ("khokhonthai", "\u{0E05}"), ("khokhuatthai", "\u{0E03}"),
        ("khokhwaithai", "\u{0E04}"), ("khomutthai", "\u{0E5B}"), ("khook", "\u{0199}"),
        ("khorakhangthai", "\u{0E06}"), ("khzsquare", "\u{3391}"), ("kihiragana", "\u{304D}"),
        ("kikatakana", "\u{30AD}"), ("kikatakanahalfwidth", "\u{FF77}"),
        ("kiroguramusquare", "\u{3315}"), ("kiromeetorusquare", "\u{3316}"),
        ("kirosquare", "\u{3314}"), ("kiyeokacirclekorean", "\u{326E}"),
        ("kiyeokaparenkorean", "\u{320E}"), ("kiyeokcirclekorean", "\u{3260}"),
        ("kiyeokkorean", "\u{3131}"), ("kiyeokparenkorean", "\u{3200}"),
        ("kiyeoksioskorean", "\u{3133}"), ("kjecyrillic", "\u{045C}"),
        ("klinebelow", "\u{1E35}"), ("klsquare", "\u{3398}"), ("kmcubedsquare", "\u{33A6}"),
        ("kmonospace", "\u{FF4B}"), ("kmsquaredsquare", "\u{33A2}"),
        ("kohiragana", "\u{3053}"), ("kohmsquare", "\u{33C0}"), ("kokaithai", "\u{0E01}"),
        ("kokatakana", "\u{30B3}"), ("kokatakanahalfwidth", "\u{FF7A}"),
        ("kooposquare", "\u{331E}"), ("koppacyrillic", "\u{0481}"),
        ("koreanstandardsymbol", "\u{327F}"), ("koroniscmb", "\u{0343}"),
        ("kparen", "\u{24A6}"), ("kpasquare", "\u{33AA}"), ("ksicyrillic", "\u{046F}"),
        ("ktsquare", "\u{33CF}"), ("kturned", "\u{029E}"), ("kuhiragana", "\u{304F}"),
        ("kukatakana", "\u{30AF}"), ("kukatakanahalfwidth", "\u{FF78}"),
        ("kvsquare", "\u{33B8}"), ("kwsquare", "\u{33BE}"), ("l", "l"),
        ("labengali", "\u{09B2}"), ("lacute", "\u{013A}"), ("ladeva", "\u{0932}"),
        ("lagujarati", "\u{0AB2}"), ("lagurmukhi", "\u{0A32}"),
        ("lakkhangyaothai", "\u{0E45}"), ("lamaleffinalarabic", "\u{FEFC}"),
        ("lamalefhamzaabovefinalarabic", "\u{FEF8}"),
        ("lamalefhamzaaboveisolatedarabic", "\u{FEF7}"),
        ("lamalefhamzabelowfinalarabic", "\u{FEFA}"),
        ("lamalefhamzabelowisolatedarabic", "\u{FEF9}"), ("lamalefisolatedarabic", "\u{FEFB}"),
        ("lamalefmaddaabovefinalarabic", "\u{FEF6}"),
        ("lamalefmaddaaboveisolatedarabic", "\u{FEF5}"), ("lamarabic", "\u{0644}"),
        ("lambda", "\u{03BB}"), ("lambdastroke", "\u{019B}"), ("lamed", "\u{05DC}"),
        ("lameddagesh", "\u{FB3C}"), ("lameddageshhebrew", "\u{FB3C}"),
        ("lamedhebrew", "\u{05DC}"), ("lamedholam", "\u{05DC}\u{05B9}"),
        ("lamedholamdagesh", "\u{05DC}\u{05B9}\u{05BC}"),
        ("lamedholamdageshhebrew", "\u{05DC}\u{05B9}\u{05BC}"),
        ("lamedholamhebrew", "\u{05DC}\u{05B9}"), ("lamfinalarabic", "\u{FEDE}"),
        ("lamhahinitialarabic", "\u{FCCA}"), ("laminitialarabic", "\u{FEDF}"),
        ("lamjeeminitialarabic", "\u{FCC9}"), ("lamkhahinitialarabic", "\u{FCCB}"),
        ("lamlamhehisolatedarabic", "\u{FDF2}"), ("lammedialarabic", "\u{FEE0}"),
        ("lammeemhahinitialarabic", "\u{FD88}"), ("lammeeminitialarabic", "\u{FCCC}"),
        ("lammeemjeeminitialarabic", "\u{FEDF}\u{FEE4}\u{FEA0}"),
        ("lammeemkhahinitialarabic", "\u{FEDF}\u{FEE4}\u{FEA8}"), ("largecircle", "\u{25EF}"),
        ("lbar", "\u{019A}"), ("lbelt", "\u{026C}"), ("lbopomofo", "\u{310C}"),
        ("lcaron", "\u{013E}"), ("lcedilla", "\u{013C}"), ("lcircle", "\u{24DB}"),
        ("lcircumflexbelow", "\u{1E3D}"), ("lcommaaccent", "\u{013C}"), ("ldot", "\u{0140}"),
        ("ldotaccent", "\u{0140}"), ("ldotbelow", "\u{1E37}"), ("ldotbelowmacron", "\u{1E39}"),
        ("leftangleabovecmb", "\u{031A}"), ("lefttackbelowcmb", "\u{0318}"), ("less", "<"),
        ("lessequal", "\u{2264}"), ("lessequalorgreater", "\u{22DA}"),
        ("lessmonospace", "\u{FF1C}"), ("lessorequivalent", "\u{2272}"),
        ("lessorgreater", "\u{2276}"), ("lessoverequal", "\u{2266}"),
        ("lesssmall", "\u{FE64}"), ("lezh", "\u{026E}"), ("lfblock", "\u{258C}"),
        ("lhookretroflex", "\u{026D}"), ("lira", "\u{20A4}"), ("liwnarmenian", "\u{056C}"),
        ("lj", "\u{01C9}"), ("ljecyrillic", "\u{0459}"), ("lladeva", "\u{0933}"),
        ("llagujarati", "\u{0AB3}"), ("llinebelow", "\u{1E3B}"), ("llladeva", "\u{0934}"),
        ("llvocalicbengali", "\u{09E1}"), ("llvocalicdeva", "\u{0961}"),
        ("llvocalicvowelsignbengali", "\u{09E3}"), ("llvocalicvowelsigndeva", "\u{0963}"),
        ("lmiddletilde", "\u{026B}"), ("lmonospace", "\u{FF4C}"), ("lmsquare", "\u{33D0}"),
        ("lochulathai", "\u{0E2C}"), ("logicaland", "\u{2227}"), ("logicalnot", "\u{00AC}"),
        ("logicalnotreversed", "\u{2310}"), ("logicalor", "\u{2228}"),
        ("lolingthai", "\u{0E25}"), ("longs", "\u{017F}"), ("lowlinecenterline", "\u{FE4E}"),
        ("lowlinecmb", "\u{0332}"), ("lowlinedashed", "\u{FE4D}"), ("lozenge", "\u{25CA}"),
        ("lparen", "\u{24A7}"), ("lslash", "\u{0142}"), ("lsquare", "\u{2113}"),
        ("ltshade", "\u{2591}"), ("luthai", "\u{0E26}"), ("lvocalicbengali", "\u{098C}"),
        ("lvocalicdeva", "\u{090C}"), ("lvocalicvowelsignbengali", "\u{09E2}"),
        ("lvocalicvowelsigndeva", "\u{0962}"), ("lxsquare", "\u{33D3}"), ("m", "m"),
        ("mabengali", "\u{09AE}"), ("macron", "\u{00AF}"), ("macronbelowcmb", "\u{0331}"),
        ("macroncmb", "\u{0304}"), ("macronlowmod", "\u{02CD}"),
        ("macronmonospace", "\u{FFE3}"), ("macute", "\u{1E3F}"), ("madeva", "\u{092E}"),
        ("magujarati", "\u{0AAE}"), ("magurmukhi", "\u{0A2E}"), ("mahapakhhebrew", "\u{05A4}"),
        ("mahapakhlefthebrew", "\u{05A4}"), ("mahiragana", "\u{307E}"),
        ("maichattawathai", "\u{0E4B}"), ("maiekthai", "\u{0E48}"),
        ("maihanakatthai", "\u{0E31}"), ("maitaikhuthai", "\u{0E47}"),
        ("maithothai", "\u{0E49}"), ("maitrithai", "\u{0E4A}"), ("maiyamokthai", "\u{0E46}"),
        ("makatakana", "\u{30DE}"), ("makatakanahalfwidth", "\u{FF8F}"), ("male", "\u{2642}"),
        ("mansyonsquare", "\u{3347}"), ("maqafhebrew", "\u{05BE}"), ("mars", "\u{2642}"),
        ("masoracirclehebrew", "\u{05AF}"), ("masquare", "\u{3383}"),
        ("mbopomofo", "\u{3107}"), ("mbsquare", "\u{33D4}"), ("mcircle", "\u{24DC}"),
        ("mcubedsquare", "\u{33A5}"), ("mdotaccent", "\u{1E41}"), ("mdotbelow", "\u{1E43}"),
        ("meemarabic", "\u{0645}"), ("meemfinalarabic", "\u{FEE2}"),
        ("meeminitialarabic", "\u{FEE3}"), ("meemmedialarabic", "\u{FEE4}"),
        ("meemmeeminitialarabic", "\u{FCD1}"), ("meemmeemisolatedarabic", "\u{FC48}"),
        ("meetorusquare", "\u{334D}"), ("mehiragana", "\u{3081}"),
        ("meizierasquare", "\u{337E}"), ("mekatakana", "\u{30E1}"),
        ("mekatakanahalfwidth", "\u{FF92}"), ("mem", "\u{05DE}"), ("memdagesh", "\u{FB3E}"),
        ("memdageshhebrew", "\u{FB3E}"), ("memhebrew", "\u{05DE}"),
        ("menarmenian", "\u{0574}"), ("merkhahebrew", "\u{05A5}"),
        ("merkhakefulahebrew", "\u{05A6}"), ("merkhakefulalefthebrew", "\u{05A6}"),
        ("merkhalefthebrew", "\u{05A5}"), ("mhook", "\u{0271}"), ("mhzsquare", "\u{3392}"),
        ("middledotkatakanahalfwidth", "\u{FF65}"), ("middot", "\u{00B7}"),
        ("mieumacirclekorean", "\u{3272}"), ("mieumaparenkorean", "\u{3212}"),
        ("mieumcirclekorean", "\u{3264}"), ("mieumkorean", "\u{3141}"),
        ("mieumpansioskorean", "\u{3170}"), ("mieumparenkorean", "\u{3204}"),
        ("mieumpieupkorean", "\u{316E}"), ("mieumsioskorean", "\u{316F}"),
        ("mihiragana", "\u{307F}"), ("mikatakana", "\u{30DF}"),
        ("mikatakanahalfwidth", "\u{FF90}"), ("minus", "\u{2212}"),
        ("minusbelowcmb", "\u{0320}"), ("minuscircle", "\u{2296}"), ("minusmod", "\u{02D7}"),
        ("minusplus", "\u{2213}"), ("minute", "\u{2032}"), ("miribaarusquare", "\u{334A}"),
        ("mirisquare", "\u{3349}"), ("mlonglegturned", "\u{0270}"), ("mlsquare", "\u{3396}"),
        ("mmcubedsquare", "\u{33A3}"), ("mmonospace", "\u{FF4D}"),
        ("mmsquaredsquare", "\u{339F}"), ("mohiragana", "\u{3082}"),
        ("mohmsquare", "\u{33C1}"), ("mokatakana", "\u{30E2}"),
        ("mokatakanahalfwidth", "\u{FF93}"), ("molsquare", "\u{33D6}"),
        ("momathai", "\u{0E21}"), ("moverssquare", "\u{33A7}"),
        ("moverssquaredsquare", "\u{33A8}"), ("mparen", "\u{24A8}"), ("mpasquare", "\u{33AB}"),
        ("mssquare", "\u{33B3}"), ("mturned", "\u{026F}"), ("mu", "\u{00B5}"),
        ("mu1", "\u{00B5}"), ("muasquare", "\u{3382}"), ("muchgreater", "\u{226B}"),
        ("muchless", "\u{226A}"), ("mufsquare", "\u{338C}"), ("mugreek", "\u{03BC}"),
        ("mugsquare", "\u{338D}"), ("muhiragana", "\u{3080}"), ("mukatakana", "\u{30E0}"),
        ("mukatakanahalfwidth", "\u{FF91}"), ("mulsquare", "\u{3395}"),
        ("multiply", "\u{00D7}"), ("mumsquare", "\u{339B}"), ("munahhebrew", "\u{05A3}"),
        ("munahlefthebrew", "\u{05A3}"), ("musicalnote", "\u{266A}"),
        ("musicalnotedbl", "\u{266B}"), ("musicflatsign", "\u{266D}"),
        ("musicsharpsign", "\u{266F}"), ("mussquare", "\u{33B2}"), ("muvsquare", "\u{33B6}"),
        ("muwsquare", "\u{33BC}"), ("mvmegasquare", "\u{33B9}"), ("mvsquare", "\u{33B7}"),
        ("mwmegasquare", "\u{33BF}"), ("mwsquare", "\u{33BD}"), ("n", "n"),
        ("nabengali", "\u{09A8}"), ("nabla", "\u{2207}"), ("nacute", "\u{0144}"),
        ("nadeva", "\u{0928}"), ("nagujarati", "\u{0AA8}"), ("nagurmukhi", "\u{0A28}"),
        ("nahiragana", "\u{306A}"), ("nakatakana", "\u{30CA}"),
        ("nakatakanahalfwidth", "\u{FF85}"), ("napostrophe", "\u{0149}"),
        ("nasquare", "\u{3381}"), ("nbopomofo", "\u{310B}"), ("nbspace", "\u{00A0}"),
        ("ncaron", "\u{0148}"), ("ncedilla", "\u{0146}"), ("ncircle", "\u{24DD}"),
        ("ncircumflexbelow", "\u{1E4B}"), ("ncommaaccent", "\u{0146}"),
        ("ndotaccent", "\u{1E45}"), ("ndotbelow", "\u{1E47}"), ("nehiragana", "\u{306D}"),
        ("nekatakana", "\u{30CD}"), ("nekatakanahalfwidth", "\u{FF88}"),
        ("newsheqelsign", "\u{20AA}"), ("nfsquare", "\u{338B}"), ("ngabengali", "\u{0999}"),
        ("ngadeva", "\u{0919}"), ("ngagujarati", "\u{0A99}"), ("ngagurmukhi", "\u{0A19}"),
        ("ngonguthai", "\u{0E07}"), ("nhiragana", "\u{3093}"), ("nhookleft", "\u{0272}"),
        ("nhookretroflex", "\u{0273}"), ("nieunacirclekorean", "\u{326F}"),
        ("nieunaparenkorean", "\u{320F}"), ("nieuncieuckorean", "\u{3135}"),
        ("nieuncirclekorean", "\u{3261}"), ("nieunhieuhkorean", "\u{3136}"),
        ("nieunkorean", "\u{3134}"), ("nieunpansioskorean", "\u{3168}"),
        ("nieunparenkorean", "\u{3201}"), ("nieunsioskorean", "\u{3167}"),
        ("nieuntikeutkorean", "\u{3166}"), ("nihiragana", "\u{306B}"),
        ("nikatakana", "\u{30CB}"), ("nikatakanahalfwidth", "\u{FF86}"),
        ("nikhahitthai", "\u{0E4D}"), ("nine", "9"), ("ninearabic", "\u{0669}"),
        ("ninebengali", "\u{09EF}"), ("ninecircle", "\u{2468}"),
        ("ninecircleinversesansserif", "\u{2792}"), ("ninedeva", "\u{096F}"),
        ("ninegujarati", "\u{0AEF}"), ("ninegurmukhi", "\u{0A6F}"),
        ("ninehackarabic", "\u{0669}"), ("ninehangzhou", "\u{3029}"),
        ("nineideographicparen", "\u{3228}"), ("nineinferior", "\u{2089}"),
        ("ninemonospace", "\u{FF19}"), ("nineparen", "\u{247C}"), ("nineperiod", "\u{2490}"),
        ("ninepersian", "\u{06F9}"), ("nineroman", "\u{2178}"), ("ninesuperior", "\u{2079}"),
        ("nineteencircle", "\u{2472}"), ("nineteenparen", "\u{2486}"),
        ("nineteenperiod", "\u{249A}"), ("ninethai", "\u{0E59}"), ("nj", "\u{01CC}"),
        ("njecyrillic", "\u{045A}"), ("nkatakana", "\u{30F3}"),
        ("nkatakanahalfwidth", "\u{FF9D}"), ("nlegrightlong", "\u{019E}"),
        ("nlinebelow", "\u{1E49}"), ("nmonospace", "\u{FF4E}"), ("nmsquare", "\u{339A}"),
        ("nnabengali", "\u{09A3}"), ("nnadeva", "\u{0923}"), ("nnagujarati", "\u{0AA3}"),
        ("nnagurmukhi", "\u{0A23}"), ("nnnadeva", "\u{0929}"), ("nohiragana", "\u{306E}"),
        ("nokatakana", "\u{30CE}"), ("nokatakanahalfwidth", "\u{FF89}"),
        ("nonbreakingspace", "\u{00A0}"), ("nonenthai", "\u{0E13}"), ("nonuthai", "\u{0E19}"),
        ("noonarabic", "\u{0646}"), ("noonfinalarabic", "\u{FEE6}"),
        ("noonghunnaarabic", "\u{06BA}"), ("noonghunnafinalarabic", "\u{FB9F}"),
        ("noonhehinitialarabic", "\u{FEE7}\u{FEEC}"), ("nooninitialarabic", "\u{FEE7}"),
        ("noonjeeminitialarabic", "\u{FCD2}"), ("noonjeemisolatedarabic", "\u{FC4B}"),
        ("noonmedialarabic", "\u{FEE8}"), ("noonmeeminitialarabic", "\u{FCD5}"),
        ("noonmeemisolatedarabic", "\u{FC4E}"), ("noonnoonfinalarabic", "\u{FC8D}"),
        ("notcontains", "\u{220C}"), ("notelement", "\u{2209}"), ("notelementof", "\u{2209}"),
        ("notequal", "\u{2260}"), ("notgreater", "\u{226F}"),
        ("notgreaternorequal", "\u{2271}"), ("notgreaternorless", "\u{2279}"),
        ("notidentical", "\u{2262}"), ("notless", "\u{226E}"), ("notlessnorequal", "\u{2270}"),
        ("notparallel", "\u{2226}"), ("notprecedes", "\u{2280}"), ("notsubset", "\u{2284}"),
        ("notsucceeds", "\u{2281}"), ("notsuperset", "\u{2285}"), ("nowarmenian", "\u{0576}"),
        ("nparen", "\u{24A9}"), ("nssquare", "\u{33B1}"), ("nsuperior", "\u{207F}"),
        ("ntilde", "\u{00F1}"), ("nu", "\u{03BD}"), ("nuhiragana", "\u{306C}"),
        ("nukatakana", "\u{30CC}"), ("nukatakanahalfwidth", "\u{FF87}"),
        ("nuktabengali", "\u{09BC}"), ("nuktadeva", "\u{093C}"), ("nuktagujarati", "\u{0ABC}"),
        ("nuktagurmukhi", "\u{0A3C}"), ("numbersign", "#"),
        ("numbersignmonospace", "\u{FF03}"), ("numbersignsmall", "\u{FE5F}"),
        ("numeralsigngreek", "\u{0374}"), ("numeralsignlowergreek", "\u{0375}"),
        ("numero", "\u{2116}"), ("nun", "\u{05E0}"), ("nundagesh", "\u{FB40}"),
        ("nundageshhebrew", "\u{FB40}"), ("nunhebrew", "\u{05E0}"), ("nvsquare", "\u{33B5}"),
        ("nwsquare", "\u{33BB}"), ("nyabengali", "\u{099E}"), ("nyadeva", "\u{091E}"),
        ("nyagujarati", "\u{0A9E}"), ("nyagurmukhi", "\u{0A1E}"), ("o", "o"),
        ("oacute", "\u{00F3}"), ("oangthai", "\u{0E2D}"), ("obarred", "\u{0275}"),
        ("obarredcyrillic", "\u{04E9}"), ("obarreddieresiscyrillic", "\u{04EB}"),
        ("obengali", "\u{0993}"), ("obopomofo", "\u{311B}"), ("obreve", "\u{014F}"),
        ("ocandradeva", "\u{0911}"), ("ocandragujarati", "\u{0A91}"),
        ("ocandravowelsigndeva", "\u{0949}"), ("ocandravowelsigngujarati", "\u{0AC9}"),
        ("ocaron", "\u{01D2}"), ("ocircle", "\u{24DE}"), ("ocircumflex", "\u{00F4}"),
        ("ocircumflexacute", "\u{1ED1}"), ("ocircumflexdotbelow", "\u{1ED9}"),
        ("ocircumflexgrave", "\u{1ED3}"), ("ocircumflexhookabove", "\u{1ED5}"),
        ("ocircumflextilde", "\u{1ED7}"), ("ocyrillic", "\u{043E}"), ("odblacute", "\u{0151}"),
        ("odblgrave", "\u{020D}"), ("odeva", "\u{0913}"), ("odieresis", "\u{00F6}"),
        ("odieresiscyrillic", "\u{04E7}"), ("odotbelow", "\u{1ECD}"), ("oe", "\u{0153}"),
        ("oekorean", "\u{315A}"), ("ogonek", "\u{02DB}"), ("ogonekcmb", "\u{0328}"),
        ("ograve", "\u{00F2}"), ("ogujarati", "\u{0A93}"), ("oharmenian", "\u{0585}"),
        ("ohiragana", "\u{304A}"), ("ohookabove", "\u{1ECF}"), ("ohorn", "\u{01A1}"),
        ("ohornacute", "\u{1EDB}"), ("ohorndotbelow", "\u{1EE3}"), ("ohorngrave", "\u{1EDD}"),
        ("ohornhookabove", "\u{1EDF}"), ("ohorntilde", "\u{1EE1}"),
        ("ohungarumlaut", "\u{0151}"), ("oi", "\u{01A3}"), ("oinvertedbreve", "\u{020F}"),
        ("okatakana", "\u{30AA}"), ("okatakanahalfwidth", "\u{FF75}"), ("okorean", "\u{3157}"),
        ("olehebrew", "\u{05AB}"), ("omacron", "\u{014D}"), ("omacronacute", "\u{1E53}"),
        ("omacrongrave", "\u{1E51}"), ("omdeva", "\u{0950}"), ("omega", "\u{03C9}"),
        ("omega1", "\u{03D6}"), ("omegacyrillic", "\u{0461}"),
        ("omegalatinclosed", "\u{0277}"), ("omegaroundcyrillic", "\u{047B}"),
        ("omegatitlocyrillic", "\u{047D}"), ("omegatonos", "\u{03CE}"),
        ("omgujarati", "\u{0AD0}"), ("omicron", "\u{03BF}"), ("omicrontonos", "\u{03CC}"),
        ("omonospace", "\u{FF4F}"), ("one", "1"), ("onearabic", "\u{0661}"),
        ("onebengali", "\u{09E7}"), ("onecircle", "\u{2460}"),
        ("onecircleinversesansserif", "\u{278A}"), ("onedeva", "\u{0967}"),
        ("onedotenleader", "\u{2024}"), ("oneeighth", "\u{215B}"), ("onegujarati", "\u{0AE7}"),
        ("onegurmukhi", "\u{0A67}"), ("onehackarabic", "\u{0661}"), ("onehalf", "\u{00BD}"),
        ("onehangzhou", "\u{3021}"), ("oneideographicparen", "\u{3220}"),
        ("oneinferior", "\u{2081}"), ("onemonospace", "\u{FF11}"),
        ("onenumeratorbengali", "\u{09F4}"), ("oneparen", "\u{2474}"),
        ("oneperiod", "\u{2488}"), ("onepersian", "\u{06F1}"), ("onequarter", "\u{00BC}"),
        ("oneroman", "\u{2170}"), ("onesuperior", "\u{00B9}"), ("onethai", "\u{0E51}"),
        ("onethird", "\u{2153}"), ("oogonek", "\u{01EB}"), ("oogonekmacron", "\u{01ED}"),
        ("oogurmukhi", "\u{0A13}"), ("oomatragurmukhi", "\u{0A4B}"), ("oopen", "\u{0254}"),
        ("oparen", "\u{24AA}"), ("openbullet", "\u{25E6}"), ("option", "\u{2325}"),
        ("ordfeminine", "\u{00AA}"), ("ordmasculine", "\u{00BA}"), ("orthogonal", "\u{221F}"),
        ("oshortdeva", "\u{0912}"), ("oshortvowelsigndeva", "\u{094A}"),
        ("oslash", "\u{00F8}"), ("oslashacute", "\u{01FF}"), ("osmallhiragana", "\u{3049}"),
        ("osmallkatakana", "\u{30A9}"), ("osmallkatakanahalfwidth", "\u{FF6B}"),
        ("ostrokeacute", "\u{01FF}"), ("otcyrillic", "\u{047F}"), ("otilde", "\u{00F5}"),
        ("otildeacute", "\u{1E4D}"), ("otildedieresis", "\u{1E4F}"),
        ("oubopomofo", "\u{3121}"), ("overline", "\u{203E}"),
        ("overlinecenterline", "\u{FE4A}"), ("overlinecmb", "\u{0305}"),
        ("overlinedashed", "\u{FE49}"), ("overlinedblwavy", "\u{FE4C}"),
        ("overlinewavy", "\u{FE4B}"), ("overscore", "\u{00AF}"),
        ("ovowelsignbengali", "\u{09CB}"), ("ovowelsigndeva", "\u{094B}"),
        ("ovowelsigngujarati", "\u{0ACB}"), ("p", "p"), ("paampssquare", "\u{3380}"),
        ("paasentosquare", "\u{332B}"), ("pabengali", "\u{09AA}"), ("pacute", "\u{1E55}"),
        ("padeva", "\u{092A}"), ("pagedown", "\u{21DF}"), ("pageup", "\u{21DE}"),
        ("pagujarati", "\u{0AAA}"), ("pagurmukhi", "\u{0A2A}"), ("pahiragana", "\u{3071}"),
        ("paiyannoithai", "\u{0E2F}"), ("pakatakana", "\u{30D1}"),
        ("palatalizationcyrilliccmb", "\u{0484}"), ("palochkacyrillic", "\u{04C0}"),
        ("pansioskorean", "\u{317F}"), ("paragraph", "\u{00B6}"), ("parallel", "\u{2225}"),
        ("parenleft", "("), ("parenleftaltonearabic", "\u{FD3E}"),
        ("parenleftinferior", "\u{208D}"), ("parenleftmonospace", "\u{FF08}"),
        ("parenleftsmall", "\u{FE59}"), ("parenleftsuperior", "\u{207D}"),
        ("parenleftvertical", "\u{FE35}"), ("parenright", ")"),
        ("parenrightaltonearabic", "\u{FD3F}"), ("parenrightinferior", "\u{208E}"),
        ("parenrightmonospace", "\u{FF09}"), ("parenrightsmall", "\u{FE5A}"),
        ("parenrightsuperior", "\u{207E}"), ("parenrightvertical", "\u{FE36}"),
        ("partialdiff", "\u{2202}"), ("paseqhebrew", "\u{05C0}"), ("pashtahebrew", "\u{0599}"),
        ("pasquare", "\u{33A9}"), ("patah", "\u{05B7}"), ("patah11", "\u{05B7}"),
        ("patah1d", "\u{05B7}"), ("patah2a", "\u{05B7}"), ("patahhebrew", "\u{05B7}"),
        ("patahnarrowhebrew", "\u{05B7}"), ("patahquarterhebrew", "\u{05B7}"),
        ("patahwidehebrew", "\u{05B7}"), ("pazerhebrew", "\u{05A1}"),
        ("pbopomofo", "\u{3106}"), ("pcircle", "\u{24DF}"), ("pdotaccent", "\u{1E57}"),
        ("pe", "\u{05E4}"), ("pecyrillic", "\u{043F}"), ("pedagesh", "\u{FB44}"),
        ("pedageshhebrew", "\u{FB44}"), ("peezisquare", "\u{333B}"),
        ("pefinaldageshhebrew", "\u{FB43}"), ("peharabic", "\u{067E}"),
        ("peharmenian", "\u{057A}"), ("pehebrew", "\u{05E4}"), ("pehfinalarabic", "\u{FB57}"),
        ("pehinitialarabic", "\u{FB58}"), ("pehiragana", "\u{307A}"),
        ("pehmedialarabic", "\u{FB59}"), ("pekatakana", "\u{30DA}"),
        ("pemiddlehookcyrillic", "\u{04A7}"), ("perafehebrew", "\u{FB4E}"), ("percent", "%"),
        ("percentarabic", "\u{066A}"), ("percentmonospace", "\u{FF05}"),
        ("percentsmall", "\u{FE6A}"), ("period", "."), ("periodarmenian", "\u{0589}"),
        ("periodcentered", "\u{00B7}"), ("periodhalfwidth", "\u{FF61}"),
        ("periodmonospace", "\u{FF0E}"), ("periodsmall", "\u{FE52}"),
        ("perispomenigreekcmb", "\u{0342}"), ("perpendicular", "\u{22A5}"),
        ("perthousand", "\u{2030}"), ("peseta", "\u{20A7}"), ("pfsquare", "\u{338A}"),
        ("phabengali", "\u{09AB}"), ("phadeva", "\u{092B}"), ("phagujarati", "\u{0AAB}"),
        ("phagurmukhi", "\u{0A2B}"), ("phi", "\u{03C6}"), ("phi1", "\u{03D5}"),
        ("phieuphacirclekorean", "\u{327A}"), ("phieuphaparenkorean", "\u{321A}"),
        ("phieuphcirclekorean", "\u{326C}"), ("phieuphkorean", "\u{314D}"),
        ("phieuphparenkorean", "\u{320C}"), ("philatin", "\u{0278}"),
        ("phinthuthai", "\u{0E3A}"), ("phisymbolgreek", "\u{03D5}"), ("phook", "\u{01A5}"),
        ("phophanthai", "\u{0E1E}"), ("phophungthai", "\u{0E1C}"),
        ("phosamphaothai", "\u{0E20}"), ("pi", "\u{03C0}"), ("pieupacirclekorean", "\u{3273}"),
        ("pieupaparenkorean", "\u{3213}"), ("pieupcieuckorean", "\u{3176}"),
        ("pieupcirclekorean", "\u{3265}"), ("pieupkiyeokkorean", "\u{3172}"),
        ("pieupkorean", "\u{3142}"), ("pieupparenkorean", "\u{3205}"),
        ("pieupsioskiyeokkorean", "\u{3174}"), ("pieupsioskorean", "\u{3144}"),
        ("pieupsiostikeutkorean", "\u{3175}"), ("pieupthieuthkorean", "\u{3177}"),
        ("pieuptikeutkorean", "\u{3173}"), ("pihiragana", "\u{3074}"),
        ("pikatakana", "\u{30D4}"), ("pisymbolgreek", "\u{03D6}"),
        ("piwrarmenian", "\u{0583}"), ("plus", "+"), ("plusbelowcmb", "\u{031F}"),
        ("pluscircle", "\u{2295}"), ("plusminus", "\u{00B1}"), ("plusmod", "\u{02D6}"),
        ("plusmonospace", "\u{FF0B}"), ("plussmall", "\u{FE62}"), ("plussuperior", "\u{207A}"),
        ("pmonospace", "\u{FF50}"), ("pmsquare", "\u{33D8}"), ("pohiragana", "\u{307D}"),
        ("pointingindexdownwhite", "\u{261F}"), ("pointingindexleftwhite", "\u{261C}"),
        ("pointingindexrightwhite", "\u{261E}"), ("pointingindexupwhite", "\u{261D}"),
        ("pokatakana", "\u{30DD}"), ("poplathai", "\u{0E1B}"), ("postalmark", "\u{3012}"),
        ("postalmarkface", "\u{3020}"), ("pparen", "\u{24AB}"), ("precedes", "\u{227A}"),
        ("prescription", "\u{211E}"), ("primemod", "\u{02B9}"), ("primereversed", "\u{2035}"),
        ("product", "\u{220F}"), ("projective", "\u{2305}"), ("prolongedkana", "\u{30FC}"),
        ("propellor", "\u{2318}"), ("propersubset", "\u{2282}"),
        ("propersuperset", "\u{2283}"), ("proportion", "\u{2237}"),
        ("proportional", "\u{221D}"), ("psi", "\u{03C8}"), ("psicyrillic", "\u{0471}"),
        ("psilipneumatacyrilliccmb", "\u{0486}"), ("pssquare", "\u{33B0}"),
        ("puhiragana", "\u{3077}"), ("pukatakana", "\u{30D7}"), ("pvsquare", "\u{33B4}"),
        ("pwsquare", "\u{33BA}"), ("q", "q"), ("qadeva", "\u{0958}"),
        ("qadmahebrew", "\u{05A8}"), ("qafarabic", "\u{0642}"), ("qaffinalarabic", "\u{FED6}"),
        ("qafinitialarabic", "\u{FED7}"), ("qafmedialarabic", "\u{FED8}"),
        ("qamats", "\u{05B8}"), ("qamats10", "\u{05B8}"), ("qamats1a", "\u{05B8}"),
        ("qamats1c", "\u{05B8}"), ("qamats27", "\u{05B8}"), ("qamats29", "\u{05B8}"),
        ("qamats33", "\u{05B8}"), ("qamatsde", "\u{05B8}"), ("qamatshebrew", "\u{05B8}"),
        ("qamatsnarrowhebrew", "\u{05B8}"), ("qamatsqatanhebrew", "\u{05B8}"),
        ("qamatsqatannarrowhebrew", "\u{05B8}"), ("qamatsqatanquarterhebrew", "\u{05B8}"),
        ("qamatsqatanwidehebrew", "\u{05B8}"), ("qamatsquarterhebrew", "\u{05B8}"),
        ("qamatswidehebrew", "\u{05B8}"), ("qarneyparahebrew", "\u{059F}"),
        ("qbopomofo", "\u{3111}"), ("qcircle", "\u{24E0}"), ("qhook", "\u{02A0}"),
        ("qmonospace", "\u{FF51}"), ("qof", "\u{05E7}"), ("qofdagesh", "\u{FB47}"),
        ("qofdageshhebrew", "\u{FB47}"), ("qofhatafpatah", "\u{05E7}\u{05B2}"),
        ("qofhatafpatahhebrew", "\u{05E7}\u{05B2}"), ("qofhatafsegol", "\u{05E7}\u{05B1}"),
        ("qofhatafsegolhebrew", "\u{05E7}\u{05B1}"), ("qofhebrew", "\u{05E7}"),
        ("qofhiriq", "\u{05E7}\u{05B4}"), ("qofhiriqhebrew", "\u{05E7}\u{05B4}"),
        ("qofholam", "\u{05E7}\u{05B9}"), ("qofholamhebrew", "\u{05E7}\u{05B9}"),
        ("qofpatah", "\u{05E7}\u{05B7}"), ("qofpatahhebrew", "\u{05E7}\u{05B7}"),
        ("qofqamats", "\u{05E7}\u{05B8}"), ("qofqamatshebrew", "\u{05E7}\u{05B8}"),
        ("qofqubuts", "\u{05E7}\u{05BB}"), ("qofqubutshebrew", "\u{05E7}\u{05BB}"),
        ("qofsegol", "\u{05E7}\u{05B6}"), ("qofsegolhebrew", "\u{05E7}\u{05B6}"),
        ("qofsheva", "\u{05E7}\u{05B0}"), ("qofshevahebrew", "\u{05E7}\u{05B0}"),
        ("qoftsere", "\u{05E7}\u{05B5}"), ("qoftserehebrew", "\u{05E7}\u{05B5}"),
        ("qparen", "\u{24AC}"), ("quarternote", "\u{2669}"), ("qubuts", "\u{05BB}"),
        ("qubuts18", "\u{05BB}"), ("qubuts25", "\u{05BB}"), ("qubuts31", "\u{05BB}"),
        ("qubutshebrew", "\u{05BB}"), ("qubutsnarrowhebrew", "\u{05BB}"),
        ("qubutsquarterhebrew", "\u{05BB}"), ("qubutswidehebrew", "\u{05BB}"),
        ("question", "?"), ("questionarabic", "\u{061F}"), ("questionarmenian", "\u{055E}"),
        ("questiondown", "\u{00BF}"), ("questiongreek", "\u{037E}"),
        ("questionmonospace", "\u{FF1F}"), ("quotedbl", "\u{0022}"),
        ("quotedblbase", "\u{201E}"), ("quotedblleft", "\u{201C}"),
        ("quotedblmonospace", "\u{FF02}"), ("quotedblprime", "\u{301E}"),
        ("quotedblprimereversed", "\u{301D}"), ("quotedblright", "\u{201D}"),
        ("quoteleft", "\u{2018}"), ("quoteleftreversed", "\u{201B}"),
        ("quotereversed", "\u{201B}"), ("quoteright", "\u{2019}"), ("quoterightn", "\u{0149}"),
        ("quotesinglbase", "\u{201A}"), ("quotesingle", "'"),
        ("quotesinglemonospace", "\u{FF07}"), ("r", "r"), ("raarmenian", "\u{057C}"),
        ("rabengali", "\u{09B0}"), ("racute", "\u{0155}"), ("radeva", "\u{0930}"),
        ("radical", "\u{221A}"), ("radoverssquare", "\u{33AE}"),
        ("radoverssquaredsquare", "\u{33AF}"), ("radsquare", "\u{33AD}"), ("rafe", "\u{05BF}"),
        ("rafehebrew", "\u{05BF}"), ("ragujarati", "\u{0AB0}"), ("ragurmukhi", "\u{0A30}"),
        ("rahiragana", "\u{3089}"), ("rakatakana", "\u{30E9}"),
        ("rakatakanahalfwidth", "\u{FF97}"), ("ralowerdiagonalbengali", "\u{09F1}"),
        ("ramiddlediagonalbengali", "\u{09F0}"), ("ramshorn", "\u{0264}"),
        ("ratio", "\u{2236}"), ("rbopomofo", "\u{3116}"), ("rcaron", "\u{0159}"),
        ("rcedilla", "\u{0157}"), ("rcircle", "\u{24E1}"), ("rcommaaccent", "\u{0157}"),
        ("rdblgrave", "\u{0211}"), ("rdotaccent", "\u{1E59}"), ("rdotbelow", "\u{1E5B}"),
        ("rdotbelowmacron", "\u{1E5D}"), ("referencemark", "\u{203B}"),
        ("reflexsubset", "\u{2286}"), ("reflexsuperset", "\u{2287}"),
        ("registered", "\u{00AE}"), ("reharabic", "\u{0631}"), ("reharmenian", "\u{0580}"),
        ("rehfinalarabic", "\u{FEAE}"), ("rehiragana", "\u{308C}"),
        ("rehyehaleflamarabic", "\u{0631}\u{FEF3}\u{FE8E}\u{0644}"),
        ("rekatakana", "\u{30EC}"), ("rekatakanahalfwidth", "\u{FF9A}"), ("resh", "\u{05E8}"),
        ("reshdageshhebrew", "\u{FB48}"), ("reshhatafpatah", "\u{05E8}\u{05B2}"),
        ("reshhatafpatahhebrew", "\u{05E8}\u{05B2}"), ("reshhatafsegol", "\u{05E8}\u{05B1}"),
        ("reshhatafsegolhebrew", "\u{05E8}\u{05B1}"), ("reshhebrew", "\u{05E8}"),
        ("reshhiriq", "\u{05E8}\u{05B4}"), ("reshhiriqhebrew", "\u{05E8}\u{05B4}"),
        ("reshholam", "\u{05E8}\u{05B9}"), ("reshholamhebrew", "\u{05E8}\u{05B9}"),
        ("reshpatah", "\u{05E8}\u{05B7}"), ("reshpatahhebrew", "\u{05E8}\u{05B7}"),
        ("reshqamats", "\u{05E8}\u{05B8}"), ("reshqamatshebrew", "\u{05E8}\u{05B8}"),
        ("reshqubuts", "\u{05E8}\u{05BB}"), ("reshqubutshebrew", "\u{05E8}\u{05BB}"),
        ("reshsegol", "\u{05E8}\u{05B6}"), ("reshsegolhebrew", "\u{05E8}\u{05B6}"),
        ("reshsheva", "\u{05E8}\u{05B0}"), ("reshshevahebrew", "\u{05E8}\u{05B0}"),
        ("reshtsere", "\u{05E8}\u{05B5}"), ("reshtserehebrew", "\u{05E8}\u{05B5}"),
        ("reversedtilde", "\u{223D}"), ("reviahebrew", "\u{0597}"),
        ("reviamugrashhebrew", "\u{0597}"), ("revlogicalnot", "\u{2310}"),
        ("rfishhook", "\u{027E}"), ("rfishhookreversed", "\u{027F}"),
        ("rhabengali", "\u{09DD}"), ("rhadeva", "\u{095D}"), ("rho", "\u{03C1}"),
        ("rhook", "\u{027D}"), ("rhookturned", "\u{027B}"),
        ("rhookturnedsuperior", "\u{02B5}"), ("rhosymbolgreek", "\u{03F1}"),
        ("rhotichookmod", "\u{02DE}"), ("rieulacirclekorean", "\u{3271}"),
        ("rieulaparenkorean", "\u{3211}"), ("rieulcirclekorean", "\u{3263}"),
        ("rieulhieuhkorean", "\u{3140}"), ("rieulkiyeokkorean", "\u{313A}"),
        ("rieulkiyeoksioskorean", "\u{3169}"), ("rieulkorean", "\u{3139}"),
        ("rieulmieumkorean", "\u{313B}"), ("rieulpansioskorean", "\u{316C}"),
        ("rieulparenkorean", "\u{3203}"), ("rieulphieuphkorean", "\u{313F}"),
        ("rieulpieupkorean", "\u{313C}"), ("rieulpieupsioskorean", "\u{316B}"),
        ("rieulsioskorean", "\u{313D}"), ("rieulthieuthkorean", "\u{313E}"),
        ("rieultikeutkorean", "\u{316A}"), ("rieulyeorinhieuhkorean", "\u{316D}"),
        ("rightangle", "\u{221F}"), ("righttackbelowcmb", "\u{0319}"),
        ("righttriangle", "\u{22BF}"), ("rihiragana", "\u{308A}"), ("rikatakana", "\u{30EA}"),
        ("rikatakanahalfwidth", "\u{FF98}"), ("ring", "\u{02DA}"),
        ("ringbelowcmb", "\u{0325}"), ("ringcmb", "\u{030A}"), ("ringhalfleft", "\u{02BF}"),
        ("ringhalfleftarmenian", "\u{0559}"), ("ringhalfleftbelowcmb", "\u{031C}"),
        ("ringhalfleftcentered", "\u{02D3}"), ("ringhalfright", "\u{02BE}"),
        ("ringhalfrightbelowcmb", "\u{0339}"), ("ringhalfrightcentered", "\u{02D2}"),
        ("rinvertedbreve", "\u{0213}"), ("rittorusquare", "\u{3351}"),
        ("rlinebelow", "\u{1E5F}"), ("rlongleg", "\u{027C}"), ("rlonglegturned", "\u{027A}"),
        ("rmonospace", "\u{FF52}"), ("rohiragana", "\u{308D}"), ("rokatakana", "\u{30ED}"),
        ("rokatakanahalfwidth", "\u{FF9B}"), ("roruathai", "\u{0E23}"), ("rparen", "\u{24AD}"),
        ("rrabengali", "\u{09DC}"), ("rradeva", "\u{0931}"), ("rragurmukhi", "\u{0A5C}"),
        ("rreharabic", "\u{0691}"), ("rrehfinalarabic", "\u{FB8D}"),
        ("rrvocalicbengali", "\u{09E0}"), ("rrvocalicdeva", "\u{0960}"),
        ("rrvocalicgujarati", "\u{0AE0}"), ("rrvocalicvowelsignbengali", "\u{09C4}"),
        ("rrvocalicvowelsigndeva", "\u{0944}"), ("rrvocalicvowelsigngujarati", "\u{0AC4}"),
        ("rtblock", "\u{2590}"), ("rturned", "\u{0279}"), ("rturnedsuperior", "\u{02B4}"),
        ("ruhiragana", "\u{308B}"), ("rukatakana", "\u{30EB}"),
        ("rukatakanahalfwidth", "\u{FF99}"), ("rupeemarkbengali", "\u{09F2}"),
        ("rupeesignbengali", "\u{09F3}"), ("ruthai", "\u{0E24}"),
        ("rvocalicbengali", "\u{098B}"), ("rvocalicdeva", "\u{090B}"),
        ("rvocalicgujarati", "\u{0A8B}"), ("rvocalicvowelsignbengali", "\u{09C3}"),
        ("rvocalicvowelsigndeva", "\u{0943}"), ("rvocalicvowelsigngujarati", "\u{0AC3}"),
        ("s", "s"), ("sabengali", "\u{09B8}"), ("sacute", "\u{015B}"),
        ("sacutedotaccent", "\u{1E65}"), ("sadarabic", "\u{0635}"), ("sadeva", "\u{0938}"),
        ("sadfinalarabic", "\u{FEBA}"), ("sadinitialarabic", "\u{FEBB}"),
        ("sadmedialarabic", "\u{FEBC}"), ("sagujarati", "\u{0AB8}"),
        ("sagurmukhi", "\u{0A38}"), ("sahiragana", "\u{3055}"), ("sakatakana", "\u{30B5}"),
        ("sakatakanahalfwidth", "\u{FF7B}"), ("sallallahoualayhewasallamarabic", "\u{FDFA}"),
        ("samekh", "\u{05E1}"), ("samekhdagesh", "\u{FB41}"),
        ("samekhdageshhebrew", "\u{FB41}"), ("samekhhebrew", "\u{05E1}"),
        ("saraaathai", "\u{0E32}"), ("saraaethai", "\u{0E41}"),
        ("saraaimaimalaithai", "\u{0E44}"), ("saraaimaimuanthai", "\u{0E43}"),
        ("saraamthai", "\u{0E33}"), ("saraathai", "\u{0E30}"), ("saraethai", "\u{0E40}"),
        ("saraiithai", "\u{0E35}"), ("saraithai", "\u{0E34}"), ("saraothai", "\u{0E42}"),
        ("saraueethai", "\u{0E37}"), ("sarauethai", "\u{0E36}"), ("sarauthai", "\u{0E38}"),
        ("sarauuthai", "\u{0E39}"), ("sbopomofo", "\u{3119}"), ("scaron", "\u{0161}"),
        ("scarondotaccent", "\u{1E67}"), ("scedilla", "\u{015F}"), ("schwa", "\u{0259}"),
        ("schwacyrillic", "\u{04D9}"), ("schwadieresiscyrillic", "\u{04DB}"),
        ("schwahook", "\u{025A}"), ("scircle", "\u{24E2}"), ("scircumflex", "\u{015D}"),
        ("scommaaccent", "\u{0219}"), ("sdotaccent", "\u{1E61}"), ("sdotbelow", "\u{1E63}"),
        ("sdotbelowdotaccent", "\u{1E69}"), ("seagullbelowcmb", "\u{033C}"),
        ("second", "\u{2033}"), ("secondtonechinese", "\u{02CA}"), ("section", "\u{00A7}"),
        ("seenarabic", "\u{0633}"), ("seenfinalarabic", "\u{FEB2}"),
        ("seeninitialarabic", "\u{FEB3}"), ("seenmedialarabic", "\u{FEB4}"),
        ("segol", "\u{05B6}"), ("segol13", "\u{05B6}"), ("segol1f", "\u{05B6}"),
        ("segol2c", "\u{05B6}"), ("segolhebrew", "\u{05B6}"),
        ("segolnarrowhebrew", "\u{05B6}"), ("segolquarterhebrew", "\u{05B6}"),
        ("segoltahebrew", "\u{0592}"), ("segolwidehebrew", "\u{05B6}"),
        ("seharmenian", "\u{057D}"), ("sehiragana", "\u{305B}"), ("sekatakana", "\u{30BB}"),
        ("sekatakanahalfwidth", "\u{FF7E}"), ("semicolon", ";"),
        ("semicolonarabic", "\u{061B}"), ("semicolonmonospace", "\u{FF1B}"),
        ("semicolonsmall", "\u{FE54}"), ("semivoicedmarkkana", "\u{309C}"),
        ("semivoicedmarkkanahalfwidth", "\u{FF9F}"), ("sentisquare", "\u{3322}"),
        ("sentosquare", "\u{3323}"), ("seven", "7"), ("sevenarabic", "\u{0667}"),
        ("sevenbengali", "\u{09ED}"), ("sevencircle", "\u{2466}"),
        ("sevencircleinversesansserif", "\u{2790}"), ("sevendeva", "\u{096D}"),
        ("seveneighths", "\u{215E}"), ("sevengujarati", "\u{0AED}"),
        ("sevengurmukhi", "\u{0A6D}"), ("sevenhackarabic", "\u{0667}"),
        ("sevenhangzhou", "\u{3027}"), ("sevenideographicparen", "\u{3226}"),
        ("seveninferior", "\u{2087}"), ("sevenmonospace", "\u{FF17}"),
        ("sevenparen", "\u{247A}"), ("sevenperiod", "\u{248E}"), ("sevenpersian", "\u{06F7}"),
        ("sevenroman", "\u{2176}"), ("sevensuperior", "\u{2077}"),
        ("seventeencircle", "\u{2470}"), ("seventeenparen", "\u{2484}"),
        ("seventeenperiod", "\u{2498}"), ("seventhai", "\u{0E57}"), ("sfthyphen", "\u{00AD}"),
        ("shaarmenian", "\u{0577}"), ("shabengali", "\u{09B6}"), ("shacyrillic", "\u{0448}"),
        ("shaddaarabic", "\u{0651}"), ("shaddadammaarabic", "\u{FC61}"),
        ("shaddadammatanarabic", "\u{FC5E}"), ("shaddafathaarabic", "\u{FC60}"),
        ("shaddafathatanarabic", "\u{0651}\u{064B}"), ("shaddakasraarabic", "\u{FC62}"),
        ("shaddakasratanarabic", "\u{FC5F}"), ("shade", "\u{2592}"), ("shadedark", "\u{2593}"),
        ("shadelight", "\u{2591}"), ("shademedium", "\u{2592}"), ("shadeva", "\u{0936}"),
        ("shagujarati", "\u{0AB6}"), ("shagurmukhi", "\u{0A36}"),
        ("shalshelethebrew", "\u{0593}"), ("shbopomofo", "\u{3115}"),
        ("shchacyrillic", "\u{0449}"), ("sheenarabic", "\u{0634}"),
        ("sheenfinalarabic", "\u{FEB6}"), ("sheeninitialarabic", "\u{FEB7}"),
        ("sheenmedialarabic", "\u{FEB8}"), ("sheicoptic", "\u{03E3}"), ("sheqel", "\u{20AA}"),
        ("sheqelhebrew", "\u{20AA}"), ("sheva", "\u{05B0}"), ("sheva115", "\u{05B0}"),
        ("sheva15", "\u{05B0}"), ("sheva22", "\u{05B0}"), ("sheva2e", "\u{05B0}"),
        ("shevahebrew", "\u{05B0}"), ("shevanarrowhebrew", "\u{05B0}"),
        ("shevaquarterhebrew", "\u{05B0}"), ("shevawidehebrew", "\u{05B0}"),
        ("shhacyrillic", "\u{04BB}"), ("shimacoptic", "\u{03ED}"), ("shin", "\u{05E9}"),
        ("shindagesh", "\u{FB49}"), ("shindageshhebrew", "\u{FB49}"),
        ("shindageshshindot", "\u{FB2C}"), ("shindageshshindothebrew", "\u{FB2C}"),
        ("shindageshsindot", "\u{FB2D}"), ("shindageshsindothebrew", "\u{FB2D}"),
        ("shindothebrew", "\u{05C1}"), ("shinhebrew", "\u{05E9}"), ("shinshindot", "\u{FB2A}"),
        ("shinshindothebrew", "\u{FB2A}"), ("shinsindot", "\u{FB2B}"),
        ("shinsindothebrew", "\u{FB2B}"), ("shook", "\u{0282}"), ("sigma", "\u{03C3}"),
        ("sigma1", "\u{03C2}"), ("sigmafinal", "\u{03C2}"),
        ("sigmalunatesymbolgreek", "\u{03F2}"), ("sihiragana", "\u{3057}"),
        ("sikatakana", "\u{30B7}"), ("sikatakanahalfwidth", "\u{FF7C}"),
        ("siluqhebrew", "\u{05BD}"), ("siluqlefthebrew", "\u{05BD}"), ("similar", "\u{223C}"),
        ("sindothebrew", "\u{05C2}"), ("siosacirclekorean", "\u{3274}"),
        ("siosaparenkorean", "\u{3214}"), ("sioscieuckorean", "\u{317E}"),
        ("sioscirclekorean", "\u{3266}"), ("sioskiyeokkorean", "\u{317A}"),
        ("sioskorean", "\u{3145}"), ("siosnieunkorean", "\u{317B}"),
        ("siosparenkorean", "\u{3206}"), ("siospieupkorean", "\u{317D}"),
        ("siostikeutkorean", "\u{317C}"), ("six", "6"), ("sixarabic", "\u{0666}"),
        ("sixbengali", "\u{09EC}"), ("sixcircle", "\u{2465}"),
        ("sixcircleinversesansserif", "\u{278F}"), ("sixdeva", "\u{096C}"),
        ("sixgujarati", "\u{0AEC}"), ("sixgurmukhi", "\u{0A6C}"),
        ("sixhackarabic", "\u{0666}"), ("sixhangzhou", "\u{3026}"),
        ("sixideographicparen", "\u{3225}"), ("sixinferior", "\u{2086}"),
        ("sixmonospace", "\u{FF16}"), ("sixparen", "\u{2479}"), ("sixperiod", "\u{248D}"),
        ("sixpersian", "\u{06F6}"), ("sixroman", "\u{2175}"), ("sixsuperior", "\u{2076}"),
        ("sixteencircle", "\u{246F}"), ("sixteencurrencydenominatorbengali", "\u{09F9}"),
        ("sixteenparen", "\u{2483}"), ("sixteenperiod", "\u{2497}"), ("sixthai", "\u{0E56}"),
        ("slash", "/"), ("slashmonospace", "\u{FF0F}"), ("slong", "\u{017F}"),
        ("slongdotaccent", "\u{1E9B}"), ("smileface", "\u{263A}"), ("smonospace", "\u{FF53}"),
        ("sofpasuqhebrew", "\u{05C3}"), ("softhyphen", "\u{00AD}"),
        ("softsigncyrillic", "\u{044C}"), ("sohiragana", "\u{305D}"),
        ("sokatakana", "\u{30BD}"), ("sokatakanahalfwidth", "\u{FF7F}"),
        ("soliduslongoverlaycmb", "\u{0338}"), ("solidusshortoverlaycmb", "\u{0337}"),
        ("sorusithai", "\u{0E29}"), ("sosalathai", "\u{0E28}"), ("sosothai", "\u{0E0B}"),
        ("sosuathai", "\u{0E2A}"), ("space", " "), ("spacehackarabic", " "),
        ("spade", "\u{2660}"), ("spadesuitblack", "\u{2660}"), ("spadesuitwhite", "\u{2664}"),
        ("sparen", "\u{24AE}"), ("squarebelowcmb", "\u{033B}"), ("squarecc", "\u{33C4}"),
        ("squarecm", "\u{339D}"), ("squarediagonalcrosshatchfill", "\u{25A9}"),
        ("squarehorizontalfill", "\u{25A4}"), ("squarekg", "\u{338F}"),
        ("squarekm", "\u{339E}"), ("squarekmcapital", "\u{33CE}"), ("squareln", "\u{33D1}"),
        ("squarelog", "\u{33D2}"), ("squaremg", "\u{338E}"), ("squaremil", "\u{33D5}"),
        ("squaremm", "\u{339C}"), ("squaremsquared", "\u{33A1}"),
        ("squareorthogonalcrosshatchfill", "\u{25A6}"),
        ("squareupperlefttolowerrightfill", "\u{25A7}"),
        ("squareupperrighttolowerleftfill", "\u{25A8}"), ("squareverticalfill", "\u{25A5}"),
        ("squarewhitewithsmallblack", "\u{25A3}"), ("srsquare", "\u{33DB}"),
        ("ssabengali", "\u{09B7}"), ("ssadeva", "\u{0937}"), ("ssagujarati", "\u{0AB7}"),
        ("ssangcieuckorean", "\u{3149}"), ("ssanghieuhkorean", "\u{3185}"),
        ("ssangieungkorean", "\u{3180}"), ("ssangkiyeokkorean", "\u{3132}"),
        ("ssangnieunkorean", "\u{3165}"), ("ssangpieupkorean", "\u{3143}"),
        ("ssangsioskorean", "\u{3146}"), ("ssangtikeutkorean", "\u{3138}"),
        ("sterling", "\u{00A3}"), ("sterlingmonospace", "\u{FFE1}"),
        ("strokelongoverlaycmb", "\u{0336}"), ("strokeshortoverlaycmb", "\u{0335}"),
        ("subset", "\u{2282}"), ("subsetnotequal", "\u{228A}"), ("subsetorequal", "\u{2286}"),
        ("succeeds", "\u{227B}"), ("suchthat", "\u{220B}"), ("suhiragana", "\u{3059}"),
        ("sukatakana", "\u{30B9}"), ("sukatakanahalfwidth", "\u{FF7D}"),
        ("sukunarabic", "\u{0652}"), ("summation", "\u{2211}"), ("sun", "\u{263C}"),
        ("superset", "\u{2283}"), ("supersetnotequal", "\u{228B}"),
        ("supersetorequal", "\u{2287}"), ("svsquare", "\u{33DC}"),
        ("syouwaerasquare", "\u{337C}"), ("t", "t"), ("tabengali", "\u{09A4}"),
        ("tackdown", "\u{22A4}"), ("tackleft", "\u{22A3}"), ("tadeva", "\u{0924}"),
        ("tagujarati", "\u{0AA4}"), ("tagurmukhi", "\u{0A24}"), ("taharabic", "\u{0637}"),
        ("tahfinalarabic", "\u{FEC2}"), ("tahinitialarabic", "\u{FEC3}"),
        ("tahiragana", "\u{305F}"), ("tahmedialarabic", "\u{FEC4}"),
        ("taisyouerasquare", "\u{337D}"), ("takatakana", "\u{30BF}"),
        ("takatakanahalfwidth", "\u{FF80}"), ("tatweelarabic", "\u{0640}"),
        ("tau", "\u{03C4}"), ("tav", "\u{05EA}"), ("tavdages", "\u{FB4A}"),
        ("tavdagesh", "\u{FB4A}"), ("tavdageshhebrew", "\u{FB4A}"), ("tavhebrew", "\u{05EA}"),
        ("tbar", "\u{0167}"), ("tbopomofo", "\u{310A}"), ("tcaron", "\u{0165}"),
        ("tccurl", "\u{02A8}"), ("tcedilla", "\u{0163}"), ("tcheharabic", "\u{0686}"),
        ("tchehfinalarabic", "\u{FB7B}"), ("tchehinitialarabic", "\u{FB7C}"),
        ("tchehmedialarabic", "\u{FB7D}"), ("tchehmeeminitialarabic", "\u{FB7C}\u{FEE4}"),
        ("tcircle", "\u{24E3}"), ("tcircumflexbelow", "\u{1E71}"),
        ("tcommaaccent", "\u{0163}"), ("tdieresis", "\u{1E97}"), ("tdotaccent", "\u{1E6B}"),
        ("tdotbelow", "\u{1E6D}"), ("tecyrillic", "\u{0442}"),
        ("tedescendercyrillic", "\u{04AD}"), ("teharabic", "\u{062A}"),
        ("tehfinalarabic", "\u{FE96}"), ("tehhahinitialarabic", "\u{FCA2}"),
        ("tehhahisolatedarabic", "\u{FC0C}"), ("tehinitialarabic", "\u{FE97}"),
        ("tehiragana", "\u{3066}"), ("tehjeeminitialarabic", "\u{FCA1}"),
        ("tehjeemisolatedarabic", "\u{FC0B}"), ("tehmarbutaarabic", "\u{0629}"),
        ("tehmarbutafinalarabic", "\u{FE94}"), ("tehmedialarabic", "\u{FE98}"),
        ("tehmeeminitialarabic", "\u{FCA4}"), ("tehmeemisolatedarabic", "\u{FC0E}"),
        ("tehnoonfinalarabic", "\u{FC73}"), ("tekatakana", "\u{30C6}"),
        ("tekatakanahalfwidth", "\u{FF83}"), ("telephone", "\u{2121}"),
        ("telephoneblack", "\u{260E}"), ("telishagedolahebrew", "\u{05A0}"),
        ("telishaqetanahebrew", "\u{05A9}"), ("tencircle", "\u{2469}"),
        ("tenideographicparen", "\u{3229}"), ("tenparen", "\u{247D}"),
        ("tenperiod", "\u{2491}"), ("tenroman", "\u{2179}"), ("tesh", "\u{02A7}"),
        ("tet", "\u{05D8}"), ("tetdagesh", "\u{FB38}"), ("tetdageshhebrew", "\u{FB38}"),
        ("tethebrew", "\u{05D8}"), ("tetsecyrillic", "\u{04B5}"), ("tevirhebrew", "\u{059B}"),
        ("tevirlefthebrew", "\u{059B}"), ("thabengali", "\u{09A5}"), ("thadeva", "\u{0925}"),
        ("thagujarati", "\u{0AA5}"), ("thagurmukhi", "\u{0A25}"), ("thalarabic", "\u{0630}"),
        ("thalfinalarabic", "\u{FEAC}"), ("thanthakhatthai", "\u{0E4C}"),
        ("theharabic", "\u{062B}"), ("thehfinalarabic", "\u{FE9A}"),
        ("thehinitialarabic", "\u{FE9B}"), ("thehmedialarabic", "\u{FE9C}"),
        ("thereexists", "\u{2203}"), ("therefore", "\u{2234}"), ("theta", "\u{03B8}"),
        ("theta1", "\u{03D1}"), ("thetasymbolgreek", "\u{03D1}"),
        ("thieuthacirclekorean", "\u{3279}"), ("thieuthaparenkorean", "\u{3219}"),
        ("thieuthcirclekorean", "\u{326B}"), ("thieuthkorean", "\u{314C}"),
        ("thieuthparenkorean", "\u{320B}"), ("thirteencircle", "\u{246C}"),
        ("thirteenparen", "\u{2480}"), ("thirteenperiod", "\u{2494}"),
        ("thonangmonthothai", "\u{0E11}"), ("thook", "\u{01AD}"),
        ("thophuthaothai", "\u{0E12}"), ("thorn", "\u{00FE}"), ("thothahanthai", "\u{0E17}"),
        ("thothanthai", "\u{0E10}"), ("thothongthai", "\u{0E18}"),
        ("thothungthai", "\u{0E16}"), ("thousandcyrillic", "\u{0482}"),
        ("thousandsseparatorarabic", "\u{066C}"), ("thousandsseparatorpersian", "\u{066C}"),
        ("three", "3"), ("threearabic", "\u{0663}"), ("threebengali", "\u{09E9}"),
        ("threecircle", "\u{2462}"), ("threecircleinversesansserif", "\u{278C}"),
        ("threedeva", "\u{0969}"), ("threeeighths", "\u{215C}"), ("threegujarati", "\u{0AE9}"),
        ("threegurmukhi", "\u{0A69}"), ("threehackarabic", "\u{0663}"),
        ("threehangzhou", "\u{3023}"), ("threeideographicparen", "\u{3222}"),
        ("threeinferior", "\u{2083}"), ("threemonospace", "\u{FF13}"),
        ("threenumeratorbengali", "\u{09F6}"), ("threeparen", "\u{2476}"),
        ("threeperiod", "\u{248A}"), ("threepersian", "\u{06F3}"),
        ("threequarters", "\u{00BE}"), ("threeroman", "\u{2172}"),
        ("threesuperior", "\u{00B3}"), ("threethai", "\u{0E53}"), ("thzsquare", "\u{3394}"),
        ("tihiragana", "\u{3061}"), ("tikatakana", "\u{30C1}"),
        ("tikatakanahalfwidth", "\u{FF81}"), ("tikeutacirclekorean", "\u{3270}"),
        ("tikeutaparenkorean", "\u{3210}"), ("tikeutcirclekorean", "\u{3262}"),
        ("tikeutkorean", "\u{3137}"), ("tikeutparenkorean", "\u{3202}"), ("tilde", "\u{02DC}"),
        ("tildebelowcmb", "\u{0330}"), ("tildecmb", "\u{0303}"), ("tildecomb", "\u{0303}"),
        ("tildedoublecmb", "\u{0360}"), ("tildeoperator", "\u{223C}"),
        ("tildeoverlaycmb", "\u{0334}"), ("tildeverticalcmb", "\u{033E}"),
        ("timescircle", "\u{2297}"), ("tipehahebrew", "\u{0596}"),
        ("tipehalefthebrew", "\u{0596}"), ("tippigurmukhi", "\u{0A70}"),
        ("titlocyrilliccmb", "\u{0483}"), ("tiwnarmenian", "\u{057F}"),
        ("tlinebelow", "\u{1E6F}"), ("tmonospace", "\u{FF54}"), ("toarmenian", "\u{0569}"),
        ("tohiragana", "\u{3068}"), ("tokatakana", "\u{30C8}"),
        ("tokatakanahalfwidth", "\u{FF84}"), ("tonebarextrahighmod", "\u{02E5}"),
        ("tonebarextralowmod", "\u{02E9}"), ("tonebarhighmod", "\u{02E6}"),
        ("tonebarlowmod", "\u{02E8}"), ("tonebarmidmod", "\u{02E7}"), ("tonefive", "\u{01BD}"),
        ("tonesix", "\u{0185}"), ("tonetwo", "\u{01A8}"), ("tonos", "\u{0384}"),
        ("tonsquare", "\u{3327}"), ("topatakthai", "\u{0E0F}"),
        ("tortoiseshellbracketleft", "\u{3014}"),
        ("tortoiseshellbracketleftsmall", "\u{FE5D}"),
        ("tortoiseshellbracketleftvertical", "\u{FE39}"),
        ("tortoiseshellbracketright", "\u{3015}"),
        ("tortoiseshellbracketrightsmall", "\u{FE5E}"),
        ("tortoiseshellbracketrightvertical", "\u{FE3A}"), ("totaothai", "\u{0E15}"),
        ("tpalatalhook", "\u{01AB}"), ("tparen", "\u{24AF}"), ("trademark", "\u{2122}"),
        ("tretroflexhook", "\u{0288}"), ("triagdn", "\u{25BC}"), ("triaglf", "\u{25C4}"),
        ("triagrt", "\u{25BA}"), ("triagup", "\u{25B2}"), ("ts", "\u{02A6}"),
        ("tsadi", "\u{05E6}"), ("tsadidagesh", "\u{FB46}"), ("tsadidageshhebrew", "\u{FB46}"),
        ("tsadihebrew", "\u{05E6}"), ("tsecyrillic", "\u{0446}"), ("tsere", "\u{05B5}"),
        ("tsere12", "\u{05B5}"), ("tsere1e", "\u{05B5}"), ("tsere2b", "\u{05B5}"),
        ("tserehebrew", "\u{05B5}"), ("tserenarrowhebrew", "\u{05B5}"),
        ("tserequarterhebrew", "\u{05B5}"), ("tserewidehebrew", "\u{05B5}"),
        ("tshecyrillic", "\u{045B}"), ("ttabengali", "\u{099F}"), ("ttadeva", "\u{091F}"),
        ("ttagujarati", "\u{0A9F}"), ("ttagurmukhi", "\u{0A1F}"), ("tteharabic", "\u{0679}"),
        ("ttehfinalarabic", "\u{FB67}"), ("ttehinitialarabic", "\u{FB68}"),
        ("ttehmedialarabic", "\u{FB69}"), ("tthabengali", "\u{09A0}"),
        ("tthadeva", "\u{0920}"), ("tthagujarati", "\u{0AA0}"), ("tthagurmukhi", "\u{0A20}"),
        ("tturned", "\u{0287}"), ("tuhiragana", "\u{3064}"), ("tukatakana", "\u{30C4}"),
        ("tukatakanahalfwidth", "\u{FF82}"), ("tusmallhiragana", "\u{3063}"),
        ("tusmallkatakana", "\u{30C3}"), ("tusmallkatakanahalfwidth", "\u{FF6F}"),
        ("twelvecircle", "\u{246B}"), ("twelveparen", "\u{247F}"),
        ("twelveperiod", "\u{2493}"), ("twelveroman", "\u{217B}"),
        ("twentycircle", "\u{2473}"), ("twentyhangzhou", "\u{5344}"),
        ("twentyparen", "\u{2487}"), ("twentyperiod", "\u{249B}"), ("two", "2"),
        ("twoarabic", "\u{0662}"), ("twobengali", "\u{09E8}"), ("twocircle", "\u{2461}"),
        ("twocircleinversesansserif", "\u{278B}"), ("twodeva", "\u{0968}"),
        ("twodotenleader", "\u{2025}"), ("twodotleader", "\u{2025}"),
        ("twodotleadervertical", "\u{FE30}"), ("twogujarati", "\u{0AE8}"),
        ("twogurmukhi", "\u{0A68}"), ("twohackarabic", "\u{0662}"),
        ("twohangzhou", "\u{3022}"), ("twoideographicparen", "\u{3221}"),
        ("twoinferior", "\u{2082}"), ("twomonospace", "\u{FF12}"),
        ("twonumeratorbengali", "\u{09F5}"), ("twoparen", "\u{2475}"),
        ("twoperiod", "\u{2489}"), ("twopersian", "\u{06F2}"), ("tworoman", "\u{2171}"),
        ("twostroke", "\u{01BB}"), ("twosuperior", "\u{00B2}"), ("twothai", "\u{0E52}"),
        ("twothirds", "\u{2154}"), ("u", "u"), ("uacute", "\u{00FA}"), ("ubar", "\u{0289}"),
        ("ubengali", "\u{0989}"), ("ubopomofo", "\u{3128}"), ("ubreve", "\u{016D}"),
        ("ucaron", "\u{01D4}"), ("ucircle", "\u{24E4}"), ("ucircumflex", "\u{00FB}"),
        ("ucircumflexbelow", "\u{1E77}"), ("ucyrillic", "\u{0443}"),
        ("udattadeva", "\u{0951}"), ("udblacute", "\u{0171}"), ("udblgrave", "\u{0215}"),
        ("udeva", "\u{0909}"), ("udieresis", "\u{00FC}"), ("udieresisacute", "\u{01D8}"),
        ("udieresisbelow", "\u{1E73}"), ("udieresiscaron", "\u{01DA}"),
        ("udieresiscyrillic", "\u{04F1}"), ("udieresisgrave", "\u{01DC}"),
        ("udieresismacron", "\u{01D6}"), ("udotbelow", "\u{1EE5}"), ("ugrave", "\u{00F9}"),
        ("ugujarati", "\u{0A89}"), ("ugurmukhi", "\u{0A09}"), ("uhiragana", "\u{3046}"),
        ("uhookabove", "\u{1EE7}"), ("uhorn", "\u{01B0}"), ("uhornacute", "\u{1EE9}"),
        ("uhorndotbelow", "\u{1EF1}"), ("uhorngrave", "\u{1EEB}"),
        ("uhornhookabove", "\u{1EED}"), ("uhorntilde", "\u{1EEF}"),
        ("uhungarumlaut", "\u{0171}"), ("uhungarumlautcyrillic", "\u{04F3}"),
        ("uinvertedbreve", "\u{0217}"), ("ukatakana", "\u{30A6}"),
        ("ukatakanahalfwidth", "\u{FF73}"), ("ukcyrillic", "\u{0479}"),
        ("ukorean", "\u{315C}"), ("umacron", "\u{016B}"), ("umacroncyrillic", "\u{04EF}"),
        ("umacrondieresis", "\u{1E7B}"), ("umatragurmukhi", "\u{0A41}"),
        ("umonospace", "\u{FF55}"), ("underscore", "_"), ("underscoredbl", "\u{2017}"),
        ("underscoremonospace", "\u{FF3F}"), ("underscorevertical", "\u{FE33}"),
        ("underscorewavy", "\u{FE4F}"), ("union", "\u{222A}"), ("universal", "\u{2200}"),
        ("uogonek", "\u{0173}"), ("uparen", "\u{24B0}"), ("upblock", "\u{2580}"),
        ("upperdothebrew", "\u{05C4}"), ("upsilon", "\u{03C5}"),
        ("upsilondieresis", "\u{03CB}"), ("upsilondieresistonos", "\u{03B0}"),
        ("upsilonlatin", "\u{028A}"), ("upsilontonos", "\u{03CD}"),
        ("uptackbelowcmb", "\u{031D}"), ("uptackmod", "\u{02D4}"), ("uragurmukhi", "\u{0A73}"),
        ("uring", "\u{016F}"), ("ushortcyrillic", "\u{045E}"), ("usmallhiragana", "\u{3045}"),
        ("usmallkatakana", "\u{30A5}"), ("usmallkatakanahalfwidth", "\u{FF69}"),
        ("ustraightcyrillic", "\u{04AF}"), ("ustraightstrokecyrillic", "\u{04B1}"),
        ("utilde", "\u{0169}"), ("utildeacute", "\u{1E79}"), ("utildebelow", "\u{1E75}"),
        ("uubengali", "\u{098A}"), ("uudeva", "\u{090A}"), ("uugujarati", "\u{0A8A}"),
        ("uugurmukhi", "\u{0A0A}"), ("uumatragurmukhi", "\u{0A42}"),
        ("uuvowelsignbengali", "\u{09C2}"), ("uuvowelsigndeva", "\u{0942}"),
        ("uuvowelsigngujarati", "\u{0AC2}"), ("uvowelsignbengali", "\u{09C1}"),
        ("uvowelsigndeva", "\u{0941}"), ("uvowelsigngujarati", "\u{0AC1}"), ("v", "v"),
        ("vadeva", "\u{0935}"), ("vagujarati", "\u{0AB5}"), ("vagurmukhi", "\u{0A35}"),
        ("vakatakana", "\u{30F7}"), ("vav", "\u{05D5}"), ("vavdagesh", "\u{FB35}"),
        ("vavdagesh65", "\u{FB35}"), ("vavdageshhebrew", "\u{FB35}"),
        ("vavhebrew", "\u{05D5}"), ("vavholam", "\u{FB4B}"), ("vavholamhebrew", "\u{FB4B}"),
        ("vavvavhebrew", "\u{05F0}"), ("vavyodhebrew", "\u{05F1}"), ("vcircle", "\u{24E5}"),
        ("vdotbelow", "\u{1E7F}"), ("vecyrillic", "\u{0432}"), ("veharabic", "\u{06A4}"),
        ("vehfinalarabic", "\u{FB6B}"), ("vehinitialarabic", "\u{FB6C}"),
        ("vehmedialarabic", "\u{FB6D}"), ("vekatakana", "\u{30F9}"), ("venus", "\u{2640}"),
        ("verticalbar", "|"), ("verticallineabovecmb", "\u{030D}"),
        ("verticallinebelowcmb", "\u{0329}"), ("verticallinelowmod", "\u{02CC}"),
        ("verticallinemod", "\u{02C8}"), ("vewarmenian", "\u{057E}"), ("vhook", "\u{028B}"),
        ("vikatakana", "\u{30F8}"), ("viramabengali", "\u{09CD}"), ("viramadeva", "\u{094D}"),
        ("viramagujarati", "\u{0ACD}"), ("visargabengali", "\u{0983}"),
        ("visargadeva", "\u{0903}"), ("visargagujarati", "\u{0A83}"),
        ("vmonospace", "\u{FF56}"), ("voarmenian", "\u{0578}"),
        ("voicediterationhiragana", "\u{309E}"), ("voicediterationkatakana", "\u{30FE}"),
        ("voicedmarkkana", "\u{309B}"), ("voicedmarkkanahalfwidth", "\u{FF9E}"),
        ("vokatakana", "\u{30FA}"), ("vparen", "\u{24B1}"), ("vtilde", "\u{1E7D}"),
        ("vturned", "\u{028C}"), ("vuhiragana", "\u{3094}"), ("vukatakana", "\u{30F4}"),
        ("w", "w"), ("wacute", "\u{1E83}"), ("waekorean", "\u{3159}"),
        ("wahiragana", "\u{308F}"), ("wakatakana", "\u{30EF}"),
        ("wakatakanahalfwidth", "\u{FF9C}"), ("wakorean", "\u{3158}"),
        ("wasmallhiragana", "\u{308E}"), ("wasmallkatakana", "\u{30EE}"),
        ("wattosquare", "\u{3357}"), ("wavedash", "\u{301C}"),
        ("wavyunderscorevertical", "\u{FE34}"), ("wawarabic", "\u{0648}"),
        ("wawfinalarabic", "\u{FEEE}"), ("wawhamzaabovearabic", "\u{0624}"),
        ("wawhamzaabovefinalarabic", "\u{FE86}"), ("wbsquare", "\u{33DD}"),
        ("wcircle", "\u{24E6}"), ("wcircumflex", "\u{0175}"), ("wdieresis", "\u{1E85}"),
        ("wdotaccent", "\u{1E87}"), ("wdotbelow", "\u{1E89}"), ("wehiragana", "\u{3091}"),
        ("weierstrass", "\u{2118}"), ("wekatakana", "\u{30F1}"), ("wekorean", "\u{315E}"),
        ("weokorean", "\u{315D}"), ("wgrave", "\u{1E81}"), ("whitebullet", "\u{25E6}"),
        ("whitecircle", "\u{25CB}"), ("whitecircleinverse", "\u{25D9}"),
        ("whitecornerbracketleft", "\u{300E}"), ("whitecornerbracketleftvertical", "\u{FE43}"),
        ("whitecornerbracketright", "\u{300F}"),
        ("whitecornerbracketrightvertical", "\u{FE44}"), ("whitediamond", "\u{25C7}"),
        ("whitediamondcontainingblacksmalldiamond", "\u{25C8}"),
        ("whitedownpointingsmalltriangle", "\u{25BF}"),
        ("whitedownpointingtriangle", "\u{25BD}"),
        ("whiteleftpointingsmalltriangle", "\u{25C3}"),
        ("whiteleftpointingtriangle", "\u{25C1}"), ("whitelenticularbracketleft", "\u{3016}"),
        ("whitelenticularbracketright", "\u{3017}"),
        ("whiterightpointingsmalltriangle", "\u{25B9}"),
        ("whiterightpointingtriangle", "\u{25B7}"), ("whitesmallsquare", "\u{25AB}"),
        ("whitesmilingface", "\u{263A}"), ("whitesquare", "\u{25A1}"),
        ("whitestar", "\u{2606}"), ("whitetelephone", "\u{260F}"),
        ("whitetortoiseshellbracketleft", "\u{3018}"),
        ("whitetortoiseshellbracketright", "\u{3019}"),
        ("whiteuppointingsmalltriangle", "\u{25B5}"), ("whiteuppointingtriangle", "\u{25B3}"),
        ("wihiragana", "\u{3090}"), ("wikatakana", "\u{30F0}"), ("wikorean", "\u{315F}"),
        ("wmonospace", "\u{FF57}"), ("wohiragana", "\u{3092}"), ("wokatakana", "\u{30F2}"),
        ("wokatakanahalfwidth", "\u{FF66}"), ("won", "\u{20A9}"), ("wonmonospace", "\u{FFE6}"),
        ("wowaenthai", "\u{0E27}"), ("wparen", "\u{24B2}"), ("wring", "\u{1E98}"),
        ("wsuperior", "\u{02B7}"), ("wturned", "\u{028D}"), ("wynn", "\u{01BF}"), ("x", "x"),
        ("xabovecmb", "\u{033D}"), ("xbopomofo", "\u{3112}"), ("xcircle", "\u{24E7}"),
        ("xdieresis", "\u{1E8D}"), ("xdotaccent", "\u{1E8B}"), ("xeharmenian", "\u{056D}"),
        ("xi", "\u{03BE}"), ("xmonospace", "\u{FF58}"), ("xparen", "\u{24B3}"),
        ("xsuperior", "\u{02E3}"), ("y", "y"), ("yaadosquare", "\u{334E}"),
        ("yabengali", "\u{09AF}"), ("yacute", "\u{00FD}"), ("yadeva", "\u{092F}"),
        ("yaekorean", "\u{3152}"), ("yagujarati", "\u{0AAF}"), ("yagurmukhi", "\u{0A2F}"),
        ("yahiragana", "\u{3084}"), ("yakatakana", "\u{30E4}"),
        ("yakatakanahalfwidth", "\u{FF94}"), ("yakorean", "\u{3151}"),
        ("yamakkanthai", "\u{0E4E}"), ("yasmallhiragana", "\u{3083}"),
        ("yasmallkatakana", "\u{30E3}"), ("yasmallkatakanahalfwidth", "\u{FF6C}"),
        ("yatcyrillic", "\u{0463}"), ("ycircle", "\u{24E8}"), ("ycircumflex", "\u{0177}"),
        ("ydieresis", "\u{00FF}"), ("ydotaccent", "\u{1E8F}"), ("ydotbelow", "\u{1EF5}"),
        ("yeharabic", "\u{064A}"), ("yehbarreearabic", "\u{06D2}"),
        ("yehbarreefinalarabic", "\u{FBAF}"), ("yehfinalarabic", "\u{FEF2}"),
        ("yehhamzaabovearabic", "\u{0626}"), ("yehhamzaabovefinalarabic", "\u{FE8A}"),
        ("yehhamzaaboveinitialarabic", "\u{FE8B}"), ("yehhamzaabovemedialarabic", "\u{FE8C}"),
        ("yehinitialarabic", "\u{FEF3}"), ("yehmedialarabic", "\u{FEF4}"),
        ("yehmeeminitialarabic", "\u{FCDD}"), ("yehmeemisolatedarabic", "\u{FC58}"),
        ("yehnoonfinalarabic", "\u{FC94}"), ("yehthreedotsbelowarabic", "\u{06D1}"),
        ("yekorean", "\u{3156}"), ("yen", "\u{00A5}"), ("yenmonospace", "\u{FFE5}"),
        ("yeokorean", "\u{3155}"), ("yeorinhieuhkorean", "\u{3186}"),
        ("yerahbenyomohebrew", "\u{05AA}"), ("yerahbenyomolefthebrew", "\u{05AA}"),
        ("yericyrillic", "\u{044B}"), ("yerudieresiscyrillic", "\u{04F9}"),
        ("yesieungkorean", "\u{3181}"), ("yesieungpansioskorean", "\u{3183}"),
        ("yesieungsioskorean", "\u{3182}"), ("yetivhebrew", "\u{059A}"),
        ("ygrave", "\u{1EF3}"), ("yhook", "\u{01B4}"), ("yhookabove", "\u{1EF7}"),
        ("yiarmenian", "\u{0575}"), ("yicyrillic", "\u{0457}"), ("yikorean", "\u{3162}"),
        ("yinyang", "\u{262F}"), ("yiwnarmenian", "\u{0582}"), ("ymonospace", "\u{FF59}"),
        ("yod", "\u{05D9}"), ("yoddagesh", "\u{FB39}"), ("yoddageshhebrew", "\u{FB39}"),
        ("yodhebrew", "\u{05D9}"), ("yodyodhebrew", "\u{05F2}"),
        ("yodyodpatahhebrew", "\u{FB1F}"), ("yohiragana", "\u{3088}"),
        ("yoikorean", "\u{3189}"), ("yokatakana", "\u{30E8}"),
        ("yokatakanahalfwidth", "\u{FF96}"), ("yokorean", "\u{315B}"),
        ("yosmallhiragana", "\u{3087}"), ("yosmallkatakana", "\u{30E7}"),
        ("yosmallkatakanahalfwidth", "\u{FF6E}"), ("yotgreek", "\u{03F3}"),
        ("yoyaekorean", "\u{3188}"), ("yoyakorean", "\u{3187}"), ("yoyakthai", "\u{0E22}"),
        ("yoyingthai", "\u{0E0D}"), ("yparen", "\u{24B4}"), ("ypogegrammeni", "\u{037A}"),
        ("ypogegrammenigreekcmb", "\u{0345}"), ("yr", "\u{01A6}"), ("yring", "\u{1E99}"),
        ("ysuperior", "\u{02B8}"), ("ytilde", "\u{1EF9}"), ("yturned", "\u{028E}"),
        ("yuhiragana", "\u{3086}"), ("yuikorean", "\u{318C}"), ("yukatakana", "\u{30E6}"),
        ("yukatakanahalfwidth", "\u{FF95}"), ("yukorean", "\u{3160}"),
        ("yusbigcyrillic", "\u{046B}"), ("yusbigiotifiedcyrillic", "\u{046D}"),
        ("yuslittlecyrillic", "\u{0467}"), ("yuslittleiotifiedcyrillic", "\u{0469}"),
        ("yusmallhiragana", "\u{3085}"), ("yusmallkatakana", "\u{30E5}"),
        ("yusmallkatakanahalfwidth", "\u{FF6D}"), ("yuyekorean", "\u{318B}"),
        ("yuyeokorean", "\u{318A}"), ("yyabengali", "\u{09DF}"), ("yyadeva", "\u{095F}"),
        ("z", "z"), ("zaarmenian", "\u{0566}"), ("zacute", "\u{017A}"), ("zadeva", "\u{095B}"),
        ("zagurmukhi", "\u{0A5B}"), ("zaharabic", "\u{0638}"), ("zahfinalarabic", "\u{FEC6}"),
        ("zahinitialarabic", "\u{FEC7}"), ("zahiragana", "\u{3056}"),
        ("zahmedialarabic", "\u{FEC8}"), ("zainarabic", "\u{0632}"),
        ("zainfinalarabic", "\u{FEB0}"), ("zakatakana", "\u{30B6}"),
        ("zaqefgadolhebrew", "\u{0595}"), ("zaqefqatanhebrew", "\u{0594}"),
        ("zarqahebrew", "\u{0598}"), ("zayin", "\u{05D6}"), ("zayindagesh", "\u{FB36}"),
        ("zayindageshhebrew", "\u{FB36}"), ("zayinhebrew", "\u{05D6}"),
        ("zbopomofo", "\u{3117}"), ("zcaron", "\u{017E}"), ("zcircle", "\u{24E9}"),
        ("zcircumflex", "\u{1E91}"), ("zcurl", "\u{0291}"), ("zdot", "\u{017C}"),
        ("zdotaccent", "\u{017C}"), ("zdotbelow", "\u{1E93}"), ("zecyrillic", "\u{0437}"),
        ("zedescendercyrillic", "\u{0499}"), ("zedieresiscyrillic", "\u{04DF}"),
        ("zehiragana", "\u{305C}"), ("zekatakana", "\u{30BC}"), ("zero", "0"),
        ("zeroarabic", "\u{0660}"), ("zerobengali", "\u{09E6}"), ("zerodeva", "\u{0966}"),
        ("zerogujarati", "\u{0AE6}"), ("zerogurmukhi", "\u{0A66}"),
        ("zerohackarabic", "\u{0660}"), ("zeroinferior", "\u{2080}"),
        ("zeromonospace", "\u{FF10}"), ("zeropersian", "\u{06F0}"),
        ("zerosuperior", "\u{2070}"), ("zerothai", "\u{0E50}"),
        ("zerowidthjoiner", "\u{FEFF}"), ("zerowidthnonjoiner", "\u{200C}"),
        ("zerowidthspace", "\u{200B}"), ("zeta", "\u{03B6}"), ("zhbopomofo", "\u{3113}"),
        ("zhearmenian", "\u{056A}"), ("zhebrevecyrillic", "\u{04C2}"),
        ("zhecyrillic", "\u{0436}"), ("zhedescendercyrillic", "\u{0497}"),
        ("zhedieresiscyrillic", "\u{04DD}"), ("zihiragana", "\u{3058}"),
        ("zikatakana", "\u{30B8}"), ("zinorhebrew", "\u{05AE}"), ("zlinebelow", "\u{1E95}"),
        ("zmonospace", "\u{FF5A}"), ("zohiragana", "\u{305E}"), ("zokatakana", "\u{30BE}"),
        ("zparen", "\u{24B5}"), ("zretroflexhook", "\u{0290}"), ("zstroke", "\u{01B6}"),
        ("zuhiragana", "\u{305A}"), ("zukatakana", "\u{30BA}"),
    ];

/// lcdf-typetools' `texglyphlist.txt` (v2.95) - the glyph-name
    /// extensions TeX fonts use that the AGL doesn't define
    /// (`angbracketleft`, `turnstileleft`, `ceilingleft`, ...), each
    /// mapped to its first listed Unicode value. Names the AGL already
    /// defines are left out (the AGL answers for those), and so are the
    /// seven small-caps ligature names that map into the Private Use
    /// Area and the six TeX-internal names (`emptyslot`,
    /// `capitalcompwordmark`, ...) the file marks with lone-surrogate
    /// placeholders rather than real characters. Generated from the file itself, sorted for
    /// `binary_search`.
    #[rustfmt::skip]
    static TEX_GLYPHS: [(&str, &str); 264] = [
        ("Dbar", "\u{0110}"), ("Digamma", "\u{1D7CB}"), ("Finv", "\u{2132}"),
        ("Germandbls", "SS"), ("Gmir", "\u{2141}"), ("Ifractur", "\u{2111}"),
        ("Ng", "\u{014A}"), ("Omegainv", "\u{2127}"), ("Rfractur", "\u{211C}"), ("SS", "SS"),
        ("Yen", "\u{00A5}"), ("angbracketleft", "\u{27E8}"), ("angbracketright", "\u{27E9}"),
        ("anticlockwise", "\u{27F2}"), ("approxorequal", "\u{224A}"),
        ("archleftdown", "\u{21B6}"), ("archrightdown", "\u{21B7}"),
        ("arrowbothv", "\u{2195}"), ("arrowdblbothv", "\u{21D5}"),
        ("arrowleftbothalf", "\u{21BD}"), ("arrowlefttophalf", "\u{21BC}"),
        ("arrownortheast", "\u{2197}"), ("arrownorthwest", "\u{2196}"),
        ("arrowparrleftright", "\u{21C6}"), ("arrowparrrightleft", "\u{21C4}"),
        ("arrowrightbothalf", "\u{21C1}"), ("arrowrighttophalf", "\u{21C0}"),
        ("arrowsoutheast", "\u{2198}"), ("arrowsouthwest", "\u{2199}"),
        ("arrowtailleft", "\u{21A2}"), ("arrowtailright", "\u{21A3}"),
        ("arrowtripleleft", "\u{21DA}"), ("arrowtripleright", "\u{21DB}"),
        ("asteriskcentered", "\u{2217}"), ("bardbl", "\u{2225}"), ("beth", "\u{2136}"),
        ("between", "\u{226C}"), ("ceilingleft", "\u{2308}"), ("ceilingright", "\u{2309}"),
        ("check", "\u{2713}"), ("circleR", "\u{00AE}"), ("circleS", "\u{24C8}"),
        ("circleasterisk", "\u{229B}"), ("circlecopyrt", "\u{20DD}"),
        ("circledivide", "\u{2298}"), ("circledot", "\u{2299}"), ("circleequal", "\u{229C}"),
        ("circleminus", "\u{2296}"), ("circlering", "\u{229A}"), ("clockwise", "\u{27F3}"),
        ("complement", "\u{2201}"), ("compwordmark", "\u{200C}"), ("coproduct", "\u{2A3F}"),
        ("ct", "ct"), ("curlyleft", "\u{21AB}"), ("curlyright", "\u{21AC}"),
        ("cwm", "\u{200C}"), ("daleth", "\u{2138}"), ("dbar", "\u{0111}"),
        ("dblarrowdwn", "\u{21CA}"), ("dblarrowheadleft", "\u{219E}"),
        ("dblarrowheadright", "\u{21A0}"), ("dblarrowup", "\u{21C8}"),
        ("dblbracketleft", "\u{27E6}"), ("dblbracketright", "\u{27E7}"),
        ("defines", "\u{225C}"), ("diamondmath", "\u{22C4}"), ("diamondsolid", "\u{2666}"),
        ("difference", "\u{224F}"), ("dividemultiply", "\u{22C7}"), ("dotplus", "\u{2214}"),
        ("downfall", "\u{22CE}"), ("downslope", "\u{29F9}"), ("epsilon1", "\u{03F5}"),
        ("epsiloninv", "\u{03F6}"), ("equaldotleftright", "\u{2252}"),
        ("equaldotrightleft", "\u{2253}"), ("equalorfollows", "\u{22DF}"),
        ("equalorgreater", "\u{2A96}"), ("equalorless", "\u{2A95}"),
        ("equalorprecedes", "\u{22DE}"), ("equalorsimilar", "\u{2242}"),
        ("equalsdots", "\u{2251}"), ("equivasymptotic", "\u{224D}"), ("flat", "\u{266D}"),
        ("floorleft", "\u{230A}"), ("floorright", "\u{230B}"), ("follownotdbleqv", "\u{2ABA}"),
        ("follownotslnteql", "\u{2AB6}"), ("followornoteqvlnt", "\u{22E9}"),
        ("follows", "\u{227B}"), ("followsequal", "\u{2AB0}"), ("followsorcurly", "\u{227D}"),
        ("followsorequal", "\u{227F}"), ("forces", "\u{22A9}"), ("forcesbar", "\u{22AA}"),
        ("fork", "\u{22D4}"), ("frown", "\u{2322}"), ("geomequivalent", "\u{224E}"),
        ("greaterdbleqlless", "\u{2A8C}"), ("greaterdblequal", "\u{2267}"),
        ("greaterdot", "\u{22D7}"), ("greaterlessequal", "\u{22DB}"),
        ("greatermuch", "\u{226B}"), ("greaternotdblequal", "\u{2A8A}"),
        ("greaternotequal", "\u{2A88}"), ("greaterorapproxeql", "\u{2A86}"),
        ("greaterorequalslant", "\u{2A7E}"), ("greaterornotdbleql", "\u{2269}"),
        ("greaterornotequal", "\u{2269}"), ("greaterorsimilar", "\u{2273}"),
        ("harpoondownleft", "\u{21C3}"), ("harpoondownright", "\u{21C2}"),
        ("harpoonleftright", "\u{21CC}"), ("harpoonrightleft", "\u{21CB}"),
        ("harpoonupleft", "\u{21BF}"), ("harpoonupright", "\u{21BE}"), ("hyphenchar", "-"),
        ("integerdivide", "\u{2216}"), ("intercal", "\u{22BA}"), ("interrobang", "\u{203D}"),
        ("interrobangdown", "\u{2E18}"), ("intersectiondbl", "\u{22D2}"),
        ("intersectionsq", "\u{2293}"), ("latticetop", "\u{22A4}"),
        ("lessdbleqlgreater", "\u{2A8B}"), ("lessdblequal", "\u{2266}"),
        ("lessdot", "\u{22D6}"), ("lessequalgreater", "\u{22DA}"), ("lessmuch", "\u{226A}"),
        ("lessnotdblequal", "\u{2A89}"), ("lessnotequal", "\u{2A87}"),
        ("lessorapproxeql", "\u{2A85}"), ("lessorequalslant", "\u{2A7D}"),
        ("lessornotdbleql", "\u{2268}"), ("lessornotequal", "\u{2268}"),
        ("lessorsimilar", "\u{2272}"), ("longdbls", "\u{017F}\u{017F}"),
        ("longsh", "\u{017F}h"), ("longsi", "\u{017F}i"), ("longsl", "\u{017F}l"),
        ("longst", "\u{FB05}"), ("lscript", "\u{2113}"), ("maltesecross", "\u{2720}"),
        ("measuredangle", "\u{2221}"), ("multicloseleft", "\u{22C9}"),
        ("multicloseright", "\u{22CA}"), ("multimap", "\u{22B8}"),
        ("multiopenleft", "\u{22CB}"), ("multiopenright", "\u{22CC}"), ("nand", "\u{22BC}"),
        ("natural", "\u{266E}"), ("negationslash", "\u{0338}"), ("ng", "\u{014B}"),
        ("notapproxequal", "\u{2247}"), ("notarrowboth", "\u{21AE}"),
        ("notarrowleft", "\u{219A}"), ("notarrowright", "\u{219B}"), ("notbar", "\u{2224}"),
        ("notdblarrowboth", "\u{21CE}"), ("notdblarrowleft", "\u{21CD}"),
        ("notdblarrowright", "\u{21CF}"), ("notexistential", "\u{2204}"),
        ("notfollows", "\u{2281}"), ("notfollowsoreql", "\u{2AB0}\u{0338}"),
        ("notforces", "\u{22AE}"), ("notforcesextra", "\u{22AF}"),
        ("notgreaterdblequal", "\u{2267}\u{0338}"), ("notgreaterequal", "\u{2271}"),
        ("notgreaterorslnteql", "\u{2A7E}\u{0338}"), ("notlessdblequal", "\u{2266}\u{0338}"),
        ("notlessequal", "\u{2270}"), ("notlessorslnteql", "\u{2A7D}\u{0338}"),
        ("notprecedesoreql", "\u{2AAF}\u{0338}"), ("notsatisfies", "\u{22AD}"),
        ("notsimilar", "\u{2241}"), ("notsubseteql", "\u{2288}"),
        ("notsubsetordbleql", "\u{2AC5}\u{0338}"), ("notsubsetoreql", "\u{228A}"),
        ("notsuperseteql", "\u{2289}"), ("notsupersetordbleql", "\u{2AC6}\u{0338}"),
        ("notsupersetoreql", "\u{228B}"), ("nottriangeqlleft", "\u{22EC}"),
        ("nottriangeqlright", "\u{22ED}"), ("nottriangleleft", "\u{22EA}"),
        ("nottriangleright", "\u{22EB}"), ("notturnstile", "\u{22AC}"),
        ("orunderscore", "\u{22BB}"), ("owner", "\u{220B}"), ("perpcorrespond", "\u{2A5E}"),
        ("pertenthousand", "\u{2031}"), ("pi1", "\u{03D6}"), ("planckover2pi", "\u{210F}"),
        ("planckover2pi1", "\u{210F}"), ("precedenotdbleqv", "\u{2AB9}"),
        ("precedenotslnteql", "\u{2AB5}"), ("precedeornoteqvlnt", "\u{22E8}"),
        ("precedesequal", "\u{2AAF}"), ("precedesorcurly", "\u{227C}"),
        ("precedesorequal", "\u{227E}"), ("prime", "\u{2032}"), ("primereverse", "\u{2035}"),
        ("punctdash", "\u{2014}"), ("rangedash", "\u{2013}"), ("revasymptequal", "\u{22CD}"),
        ("revsimilar", "\u{223D}"), ("rho1", "\u{03F1}"), ("rightanglene", "\u{231D}"),
        ("rightanglenw", "\u{231C}"), ("rightanglese", "\u{231F}"),
        ("rightanglesw", "\u{231E}"), ("ringinequal", "\u{2256}"), ("satisfies", "\u{22A8}"),
        ("sharp", "\u{266F}"), ("shiftleft", "\u{21B0}"), ("shiftright", "\u{21B1}"),
        ("similarequal", "\u{2243}"), ("slurabove", "\u{2322}"), ("slurbelow", "\u{2323}"),
        ("smile", "\u{2323}"), ("sphericalangle", "\u{2222}"), ("square", "\u{25A1}"),
        ("squaredot", "\u{22A1}"), ("squareimage", "\u{228F}"), ("squareminus", "\u{229F}"),
        ("squaremultiply", "\u{22A0}"), ("squareoriginal", "\u{2290}"),
        ("squareplus", "\u{229E}"), ("squaresolid", "\u{25A0}"),
        ("squiggleleftright", "\u{21AD}"), ("squiggleright", "\u{21DD}"), ("st", "\u{FB06}"),
        ("star", "\u{22C6}"), ("subsetdbl", "\u{22D0}"), ("subsetdblequal", "\u{2AC5}"),
        ("subsetnoteql", "\u{228A}"), ("subsetornotdbleql", "\u{2ACB}"),
        ("subsetsqequal", "\u{2291}"), ("supersetdbl", "\u{22D1}"),
        ("supersetdblequal", "\u{2AC6}"), ("supersetnoteql", "\u{228B}"),
        ("supersetornotdbleql", "\u{2ACC}"), ("supersetsqequal", "\u{2292}"),
        ("triangle", "\u{25B3}"), ("triangledownsld", "\u{25BC}"), ("triangleinv", "\u{25BD}"),
        ("triangleleft", "\u{25C1}"), ("triangleleftequal", "\u{22B4}"),
        ("triangleleftsld", "\u{25C0}"), ("triangleright", "\u{25B7}"),
        ("trianglerightequal", "\u{22B5}"), ("trianglerightsld", "\u{25B6}"),
        ("trianglesolid", "\u{25B2}"), ("turnstileleft", "\u{22A2}"),
        ("turnstileright", "\u{22A3}"), ("uniondbl", "\u{22D3}"), ("unionmulti", "\u{228E}"),
        ("unionsq", "\u{2294}"), ("uprise", "\u{22CF}"), ("upslope", "\u{29F8}"),
        ("vector", "\u{20D7}"), ("visiblespace", "\u{2423}"), ("visualspace", "\u{2423}"),
        ("wreathproduct", "\u{2240}"),
    ];

/// The Symbol font's extensible-delimiter pieces - TeX's `cmex` uses
    /// the same names - which the AGL maps into Adobe's Private Use Area
    /// (`bracketlefttp` is U+F8EE there) but Unicode 3.2 gave real
    /// characters (`bracketlefttp` is U+23A1 LEFT SQUARE BRACKET UPPER
    /// CORNER). Generated by joining Unicode's own vendor mappings for the
    /// Symbol font: `MAPPINGS/VENDORS/ADOBE/symbol.txt` (glyph name to
    /// Symbol code) with `MAPPINGS/VENDORS/APPLE/SYMBOL.TXT` (Symbol code
    /// to Unicode). Of the 29 AGL Private Use names the join covers, this
    /// keeps the 22 no other table resolves; `radicalex` stays unknown
    /// (Apple keeps it corporate-use too), and the six serif/sans-serif
    /// `copyright`/`registered`/`trademark` names are already curated
    /// with the join's values in `agl_lookup`. Sorted for `binary_search`.
    #[rustfmt::skip]
    static SYMBOL_PIECE_GLYPHS: [(&str, &str); 22] = [
        ("arrowhorizex", "\u{23AF}"), ("arrowvertex", "\u{23D0}"), ("braceex", "\u{23AA}"),
        ("braceleftbt", "\u{23A9}"), ("braceleftmid", "\u{23A8}"),
        ("bracelefttp", "\u{23A7}"), ("bracerightbt", "\u{23AD}"),
        ("bracerightmid", "\u{23AC}"), ("bracerighttp", "\u{23AB}"),
        ("bracketleftbt", "\u{23A3}"), ("bracketleftex", "\u{23A2}"),
        ("bracketlefttp", "\u{23A1}"), ("bracketrightbt", "\u{23A6}"),
        ("bracketrightex", "\u{23A5}"), ("bracketrighttp", "\u{23A4}"),
        ("integralex", "\u{23AE}"), ("parenleftbt", "\u{239D}"),
        ("parenleftex", "\u{239C}"), ("parenlefttp", "\u{239B}"),
        ("parenrightbt", "\u{23A0}"), ("parenrightex", "\u{239F}"),
        ("parenrighttp", "\u{239E}"),
    ];

/// Adobe's ITC Zapf Dingbats Glyph List (`zapfdingbats.txt`, from
    /// adobe-type-tools/agl-aglfn): the `a1`..`a191` glyph names of the
    /// ZapfDingbats font, to Unicode's dingbats. The AGL specification
    /// consults it only when the font is ZapfDingbats (a bare `a20` means
    /// nothing elsewhere), which `difference_glyph_text`'s `zapf` flag
    /// mirrors. Its fourteen ornamental brackets (`a85`..`a96`, `a205`,
    /// `a206`) use the Unicode 3.2 characters U+2768-U+2775, where the
    /// older `zdingbat.txt` still has Private Use points. Generated from
    /// the file, sorted for `binary_search`.
    #[rustfmt::skip]
    static ZAPF_DINGBATS_GLYPHS: [(&str, &str); 201] = [
        ("a1", "\u{2701}"), ("a10", "\u{2721}"), ("a100", "\u{275E}"), ("a101", "\u{2761}"),
        ("a102", "\u{2762}"), ("a103", "\u{2763}"), ("a104", "\u{2764}"),
        ("a105", "\u{2710}"), ("a106", "\u{2765}"), ("a107", "\u{2766}"),
        ("a108", "\u{2767}"), ("a109", "\u{2660}"), ("a11", "\u{261B}"),
        ("a110", "\u{2665}"), ("a111", "\u{2666}"), ("a112", "\u{2663}"),
        ("a117", "\u{2709}"), ("a118", "\u{2708}"), ("a119", "\u{2707}"),
        ("a12", "\u{261E}"), ("a120", "\u{2460}"), ("a121", "\u{2461}"),
        ("a122", "\u{2462}"), ("a123", "\u{2463}"), ("a124", "\u{2464}"),
        ("a125", "\u{2465}"), ("a126", "\u{2466}"), ("a127", "\u{2467}"),
        ("a128", "\u{2468}"), ("a129", "\u{2469}"), ("a13", "\u{270C}"),
        ("a130", "\u{2776}"), ("a131", "\u{2777}"), ("a132", "\u{2778}"),
        ("a133", "\u{2779}"), ("a134", "\u{277A}"), ("a135", "\u{277B}"),
        ("a136", "\u{277C}"), ("a137", "\u{277D}"), ("a138", "\u{277E}"),
        ("a139", "\u{277F}"), ("a14", "\u{270D}"), ("a140", "\u{2780}"),
        ("a141", "\u{2781}"), ("a142", "\u{2782}"), ("a143", "\u{2783}"),
        ("a144", "\u{2784}"), ("a145", "\u{2785}"), ("a146", "\u{2786}"),
        ("a147", "\u{2787}"), ("a148", "\u{2788}"), ("a149", "\u{2789}"),
        ("a15", "\u{270E}"), ("a150", "\u{278A}"), ("a151", "\u{278B}"),
        ("a152", "\u{278C}"), ("a153", "\u{278D}"), ("a154", "\u{278E}"),
        ("a155", "\u{278F}"), ("a156", "\u{2790}"), ("a157", "\u{2791}"),
        ("a158", "\u{2792}"), ("a159", "\u{2793}"), ("a16", "\u{270F}"),
        ("a160", "\u{2794}"), ("a161", "\u{2192}"), ("a162", "\u{27A3}"),
        ("a163", "\u{2194}"), ("a164", "\u{2195}"), ("a165", "\u{2799}"),
        ("a166", "\u{279B}"), ("a167", "\u{279C}"), ("a168", "\u{279D}"),
        ("a169", "\u{279E}"), ("a17", "\u{2711}"), ("a170", "\u{279F}"),
        ("a171", "\u{27A0}"), ("a172", "\u{27A1}"), ("a173", "\u{27A2}"),
        ("a174", "\u{27A4}"), ("a175", "\u{27A5}"), ("a176", "\u{27A6}"),
        ("a177", "\u{27A7}"), ("a178", "\u{27A8}"), ("a179", "\u{27A9}"),
        ("a18", "\u{2712}"), ("a180", "\u{27AB}"), ("a181", "\u{27AD}"),
        ("a182", "\u{27AF}"), ("a183", "\u{27B2}"), ("a184", "\u{27B3}"),
        ("a185", "\u{27B5}"), ("a186", "\u{27B8}"), ("a187", "\u{27BA}"),
        ("a188", "\u{27BB}"), ("a189", "\u{27BC}"), ("a19", "\u{2713}"),
        ("a190", "\u{27BD}"), ("a191", "\u{27BE}"), ("a192", "\u{279A}"),
        ("a193", "\u{27AA}"), ("a194", "\u{27B6}"), ("a195", "\u{27B9}"),
        ("a196", "\u{2798}"), ("a197", "\u{27B4}"), ("a198", "\u{27B7}"),
        ("a199", "\u{27AC}"), ("a2", "\u{2702}"), ("a20", "\u{2714}"), ("a200", "\u{27AE}"),
        ("a201", "\u{27B1}"), ("a202", "\u{2703}"), ("a203", "\u{2750}"),
        ("a204", "\u{2752}"), ("a205", "\u{276E}"), ("a206", "\u{2770}"),
        ("a21", "\u{2715}"), ("a22", "\u{2716}"), ("a23", "\u{2717}"), ("a24", "\u{2718}"),
        ("a25", "\u{2719}"), ("a26", "\u{271A}"), ("a27", "\u{271B}"), ("a28", "\u{271C}"),
        ("a29", "\u{2722}"), ("a3", "\u{2704}"), ("a30", "\u{2723}"), ("a31", "\u{2724}"),
        ("a32", "\u{2725}"), ("a33", "\u{2726}"), ("a34", "\u{2727}"), ("a35", "\u{2605}"),
        ("a36", "\u{2729}"), ("a37", "\u{272A}"), ("a38", "\u{272B}"), ("a39", "\u{272C}"),
        ("a4", "\u{260E}"), ("a40", "\u{272D}"), ("a41", "\u{272E}"), ("a42", "\u{272F}"),
        ("a43", "\u{2730}"), ("a44", "\u{2731}"), ("a45", "\u{2732}"), ("a46", "\u{2733}"),
        ("a47", "\u{2734}"), ("a48", "\u{2735}"), ("a49", "\u{2736}"), ("a5", "\u{2706}"),
        ("a50", "\u{2737}"), ("a51", "\u{2738}"), ("a52", "\u{2739}"), ("a53", "\u{273A}"),
        ("a54", "\u{273B}"), ("a55", "\u{273C}"), ("a56", "\u{273D}"), ("a57", "\u{273E}"),
        ("a58", "\u{273F}"), ("a59", "\u{2740}"), ("a6", "\u{271D}"), ("a60", "\u{2741}"),
        ("a61", "\u{2742}"), ("a62", "\u{2743}"), ("a63", "\u{2744}"), ("a64", "\u{2745}"),
        ("a65", "\u{2746}"), ("a66", "\u{2747}"), ("a67", "\u{2748}"), ("a68", "\u{2749}"),
        ("a69", "\u{274A}"), ("a7", "\u{271E}"), ("a70", "\u{274B}"), ("a71", "\u{25CF}"),
        ("a72", "\u{274D}"), ("a73", "\u{25A0}"), ("a74", "\u{274F}"), ("a75", "\u{2751}"),
        ("a76", "\u{25B2}"), ("a77", "\u{25BC}"), ("a78", "\u{25C6}"), ("a79", "\u{2756}"),
        ("a8", "\u{271F}"), ("a81", "\u{25D7}"), ("a82", "\u{2758}"), ("a83", "\u{2759}"),
        ("a84", "\u{275A}"), ("a85", "\u{276F}"), ("a86", "\u{2771}"), ("a87", "\u{2772}"),
        ("a88", "\u{2773}"), ("a89", "\u{2768}"), ("a9", "\u{2720}"), ("a90", "\u{2769}"),
        ("a91", "\u{276C}"), ("a92", "\u{276D}"), ("a93", "\u{276A}"), ("a94", "\u{276B}"),
        ("a95", "\u{2774}"), ("a96", "\u{2775}"), ("a97", "\u{275B}"), ("a98", "\u{275C}"),
        ("a99", "\u{275D}"),
    ];

/// How a font's string bytes split into character codes.
#[derive(Clone, Copy, PartialEq)]
enum CodeWidth {
    /// A simple font: one byte per code.
    One,
    /// A composite (Type0) font with an `Identity-H`/`Identity-V` CMap,
    /// which every Type0 font in the real corpus uses: two bytes per
    /// code.
    Two,
    /// A composite font with any other CMap: codes are split by
    /// longest match against its ToUnicode keys, since this reader
    /// doesn't carry the predefined CJK CMaps that define them.
    Variable,
}

/// A font's glyph advances, in text space units per unit of font size
/// (a `/Widths` entry divided by 1000, or scaled by a Type 3 font's own
/// `/FontMatrix`): what moves the text position after each glyph, and
/// so what tells a word gap from the next letter of the same word.
enum Advances {
    /// A simple font's 256 codes.
    Simple(Box<[f64; 256]>),
    /// A composite font: `/W` segments (first CID, last CID, advance)
    /// sorted by first CID, and the `/DW` default. Only an Identity
    /// CMap says which CID a code is; any other CMap's codes all take
    /// the default.
    Cid {
        default: f64,
        segments: Vec<(u32, u32, f64)>,
    },
}

impl Advances {
    fn width(&self, code: &[u8], width: CodeWidth) -> f64 {
        match self {
            Advances::Simple(w) => code.iter().map(|&b| w[b as usize]).sum(),
            Advances::Cid { default, segments } => {
                let [hi, lo] = code else {
                    return *default;
                };
                if width != CodeWidth::Two {
                    return *default;
                }
                let cid = u32::from(u16::from_be_bytes([*hi, *lo]));
                let i = segments.partition_point(|s| s.0 <= cid);
                match i.checked_sub(1).map(|i| segments[i]) {
                    Some((_, last, w)) if cid <= last => w,
                    _ => *default,
                }
            }
        }
    }
}

/// Which Core 14 metrics a standard font name uses (see
/// `CORE14_LATIN_CHARS`).
enum Core14Metrics {
    /// Widths by character, in `CORE14_LATIN_CHARS` order.
    Latin(&'static [u16; 315]),
    /// Courier: every glyph 600 units.
    Fixed(u16),
    /// Symbol and ZapfDingbats: widths by code in their built-in
    /// encodings.
    ByCode(&'static [u16; 256]),
}

fn core14_metrics(name: &[u8]) -> Option<Core14Metrics> {
    Some(match name {
        b"Helvetica" | b"Helvetica-Oblique" => Core14Metrics::Latin(&HELVETICA_WIDTHS),
        b"Helvetica-Bold" | b"Helvetica-BoldOblique" => {
            Core14Metrics::Latin(&HELVETICA_BOLD_WIDTHS)
        }
        b"Times-Roman" => Core14Metrics::Latin(&TIMES_ROMAN_WIDTHS),
        b"Times-Bold" => Core14Metrics::Latin(&TIMES_BOLD_WIDTHS),
        b"Times-Italic" => Core14Metrics::Latin(&TIMES_ITALIC_WIDTHS),
        b"Times-BoldItalic" => Core14Metrics::Latin(&TIMES_BOLDITALIC_WIDTHS),
        b"Courier" | b"Courier-Bold" | b"Courier-Oblique" | b"Courier-BoldOblique" => {
            Core14Metrics::Fixed(600)
        }
        b"Symbol" => Core14Metrics::ByCode(&SYMBOL_WIDTHS),
        b"ZapfDingbats" => Core14Metrics::ByCode(&ZAPF_DINGBATS_WIDTHS),
        _ => return None,
    })
}

fn resolve_num(reader: &mut PdfReader, obj: Option<&PdfObj>, path: &Path) -> Option<f64> {
    reader.resolve(obj?, 0, path).ok()?.as_num()
}

fn resolve_array(reader: &mut PdfReader, obj: Option<&PdfObj>, path: &Path) -> Option<Vec<PdfObj>> {
    match reader.resolve(obj?, 0, path).ok()? {
        PdfObj::Array(items) => Some(items),
        _ => None,
    }
}

/// Reads a font's glyph advances (see `Advances`): a composite font's
/// `/W` and `/DW`; a simple font's `/FirstChar` and `/Widths`, scaled by
/// a Type 3 font's `/FontMatrix`; for an unembedded standard 14 font
/// with no `/Widths` (legal before PDF 1.5, and what AcroForm fields
/// still write), Adobe's Core 14 metrics. Never fails: a malformed or
/// missing entry takes the spec's own default (`/MissingWidth`, `/DW`),
/// then half an em, so a broken metric can cost spacing accuracy but
/// never the text.
fn font_advances(
    reader: &mut PdfReader,
    dict: &BTreeMap<Vec<u8>, PdfObj>,
    table: &[String; 256],
    path: &Path,
) -> Advances {
    // A `/W` array can't legitimately describe more glyphs than this.
    const MAX_W_SEGMENTS: usize = 1 << 20;
    let subtype = dict.get(b"Subtype".as_slice()).and_then(PdfObj::as_name);
    if subtype == Some(b"Type0".as_slice()) {
        let descendant = resolve_array(reader, dict.get(b"DescendantFonts".as_slice()), path)
            .and_then(
                |items| match reader.resolve(items.first()?, 0, path).ok()? {
                    PdfObj::Dict(m) => Some(m),
                    _ => None,
                },
            );
        let Some(cid_font) = descendant else {
            return Advances::Cid {
                default: 1.0,
                segments: Vec::new(),
            };
        };
        let default =
            resolve_num(reader, cid_font.get(b"DW".as_slice()), path).unwrap_or(1000.0) / 1000.0;
        let mut segments = Vec::new();
        let items = resolve_array(reader, cid_font.get(b"W".as_slice()), path).unwrap_or_default();
        let mut i = 0;
        // `c [w1 w2 ...]` gives consecutive CIDs from `c`; `c_first
        // c_last w` gives a whole range one width.
        fn push_run(segments: &mut Vec<(u32, u32, f64)>, first: u32, ws: &[PdfObj]) {
            for (k, w) in ws.iter().enumerate() {
                if segments.len() >= MAX_W_SEGMENTS {
                    break;
                }
                let (Some(w), Ok(k)) = (w.as_num(), u32::try_from(k)) else {
                    continue;
                };
                let cid = first.saturating_add(k);
                segments.push((cid, cid, w / 1000.0));
            }
        }
        while i < items.len() && segments.len() < MAX_W_SEGMENTS {
            let Some(first) = items[i].as_num().filter(|n| *n >= 0.0) else {
                break;
            };
            let first = first as u32;
            match items.get(i + 1) {
                Some(PdfObj::Array(ws)) => {
                    push_run(&mut segments, first, ws);
                    i += 2;
                }
                Some(r @ PdfObj::Ref(..)) => {
                    let Ok(PdfObj::Array(ws)) = reader.resolve(r, 0, path) else {
                        break;
                    };
                    push_run(&mut segments, first, &ws);
                    i += 2;
                }
                Some(last) => {
                    let (Some(last), Some(w)) =
                        (last.as_num(), items.get(i + 2).and_then(PdfObj::as_num))
                    else {
                        break;
                    };
                    segments.push((first, last.max(0.0) as u32, w / 1000.0));
                    i += 3;
                }
                None => break,
            }
        }
        segments.sort_by_key(|s| s.0);
        return Advances::Cid { default, segments };
    }
    let scale = if subtype == Some(b"Type3".as_slice()) {
        resolve_array(reader, dict.get(b"FontMatrix".as_slice()), path)
            .and_then(|m| m.first().and_then(PdfObj::as_num))
            .filter(|a| a.is_finite() && *a != 0.0)
            .unwrap_or(0.001)
    } else {
        0.001
    };
    let missing = match dict
        .get(b"FontDescriptor".as_slice())
        .map(|d| reader.resolve(d, 0, path))
    {
        Some(Ok(PdfObj::Dict(desc))) => {
            resolve_num(reader, desc.get(b"MissingWidth".as_slice()), path).map(|m| m * scale)
        }
        _ => None,
    };
    if let Some(ws) = resolve_array(reader, dict.get(b"Widths".as_slice()), path) {
        let first = resolve_num(reader, dict.get(b"FirstChar".as_slice()), path)
            .unwrap_or(0.0)
            .clamp(0.0, 256.0) as usize;
        let mut widths = Box::new([missing.unwrap_or(0.0); 256]);
        for (k, w) in ws.iter().enumerate() {
            let Some(slot) = widths.get_mut(first + k) else {
                break;
            };
            if let Some(w) = resolve_num(reader, Some(w), path) {
                *slot = w * scale;
            }
        }
        return Advances::Simple(widths);
    }
    let mut widths = Box::new([missing.unwrap_or(0.5); 256]);
    match base_font_name(dict).and_then(core14_metrics) {
        Some(Core14Metrics::Latin(table_widths)) => {
            for (slot, text) in widths.iter_mut().zip(table.iter()) {
                // A no-break space and a soft hyphen are drawn with
                // the space and hyphen glyphs.
                let c = text.chars().next().map(|c| match c {
                    '\u{00A0}' => ' ',
                    '\u{00AD}' => '-',
                    c => c,
                });
                if let Some(c) = c
                    && let Ok(i) = CORE14_LATIN_CHARS.binary_search(&c)
                {
                    *slot = f64::from(table_widths[i]) / 1000.0;
                }
            }
        }
        Some(Core14Metrics::Fixed(w)) => *widths = [f64::from(w) / 1000.0; 256],
        Some(Core14Metrics::ByCode(by_code)) => {
            for (slot, w) in widths.iter_mut().zip(by_code.iter()) {
                *slot = f64::from(*w) / 1000.0;
            }
        }
        None => {}
    }
    Advances::Simple(widths)
}

/// The Core 14 fonts' glyph widths (Adobe's AFM files, as shipped with
    /// matplotlib), for an unembedded standard font whose dictionary gives
    /// no `/Widths`. The twelve Latin fonts share one 315-glyph set, keyed
    /// here by each glyph's AGL character (sorted, for `binary_search`);
    /// the Oblique faces share their upright widths, and Courier is 600
    /// throughout. Symbol and ZapfDingbats are keyed by code.
    #[rustfmt::skip]
    static CORE14_LATIN_CHARS: [char; 315] = [
        '\u{0020}', '\u{0021}', '\u{0022}', '\u{0023}', '\u{0024}', '\u{0025}', '\u{0026}',
        '\u{0027}', '\u{0028}', '\u{0029}', '\u{002A}', '\u{002B}', '\u{002C}', '\u{002D}',
        '\u{002E}', '\u{002F}', '\u{0030}', '\u{0031}', '\u{0032}', '\u{0033}', '\u{0034}',
        '\u{0035}', '\u{0036}', '\u{0037}', '\u{0038}', '\u{0039}', '\u{003A}', '\u{003B}',
        '\u{003C}', '\u{003D}', '\u{003E}', '\u{003F}', '\u{0040}', '\u{0041}', '\u{0042}',
        '\u{0043}', '\u{0044}', '\u{0045}', '\u{0046}', '\u{0047}', '\u{0048}', '\u{0049}',
        '\u{004A}', '\u{004B}', '\u{004C}', '\u{004D}', '\u{004E}', '\u{004F}', '\u{0050}',
        '\u{0051}', '\u{0052}', '\u{0053}', '\u{0054}', '\u{0055}', '\u{0056}', '\u{0057}',
        '\u{0058}', '\u{0059}', '\u{005A}', '\u{005B}', '\u{005C}', '\u{005D}', '\u{005E}',
        '\u{005F}', '\u{0060}', '\u{0061}', '\u{0062}', '\u{0063}', '\u{0064}', '\u{0065}',
        '\u{0066}', '\u{0067}', '\u{0068}', '\u{0069}', '\u{006A}', '\u{006B}', '\u{006C}',
        '\u{006D}', '\u{006E}', '\u{006F}', '\u{0070}', '\u{0071}', '\u{0072}', '\u{0073}',
        '\u{0074}', '\u{0075}', '\u{0076}', '\u{0077}', '\u{0078}', '\u{0079}', '\u{007A}',
        '\u{007B}', '\u{007C}', '\u{007D}', '\u{007E}', '\u{00A1}', '\u{00A2}', '\u{00A3}',
        '\u{00A4}', '\u{00A5}', '\u{00A6}', '\u{00A7}', '\u{00A8}', '\u{00A9}', '\u{00AA}',
        '\u{00AB}', '\u{00AC}', '\u{00AE}', '\u{00AF}', '\u{00B0}', '\u{00B1}', '\u{00B2}',
        '\u{00B3}', '\u{00B4}', '\u{00B5}', '\u{00B6}', '\u{00B7}', '\u{00B8}', '\u{00B9}',
        '\u{00BA}', '\u{00BB}', '\u{00BC}', '\u{00BD}', '\u{00BE}', '\u{00BF}', '\u{00C0}',
        '\u{00C1}', '\u{00C2}', '\u{00C3}', '\u{00C4}', '\u{00C5}', '\u{00C6}', '\u{00C7}',
        '\u{00C8}', '\u{00C9}', '\u{00CA}', '\u{00CB}', '\u{00CC}', '\u{00CD}', '\u{00CE}',
        '\u{00CF}', '\u{00D0}', '\u{00D1}', '\u{00D2}', '\u{00D3}', '\u{00D4}', '\u{00D5}',
        '\u{00D6}', '\u{00D7}', '\u{00D8}', '\u{00D9}', '\u{00DA}', '\u{00DB}', '\u{00DC}',
        '\u{00DD}', '\u{00DE}', '\u{00DF}', '\u{00E0}', '\u{00E1}', '\u{00E2}', '\u{00E3}',
        '\u{00E4}', '\u{00E5}', '\u{00E6}', '\u{00E7}', '\u{00E8}', '\u{00E9}', '\u{00EA}',
        '\u{00EB}', '\u{00EC}', '\u{00ED}', '\u{00EE}', '\u{00EF}', '\u{00F0}', '\u{00F1}',
        '\u{00F2}', '\u{00F3}', '\u{00F4}', '\u{00F5}', '\u{00F6}', '\u{00F7}', '\u{00F8}',
        '\u{00F9}', '\u{00FA}', '\u{00FB}', '\u{00FC}', '\u{00FD}', '\u{00FE}', '\u{00FF}',
        '\u{0100}', '\u{0101}', '\u{0102}', '\u{0103}', '\u{0104}', '\u{0105}', '\u{0106}',
        '\u{0107}', '\u{010C}', '\u{010D}', '\u{010E}', '\u{010F}', '\u{0110}', '\u{0111}',
        '\u{0112}', '\u{0113}', '\u{0116}', '\u{0117}', '\u{0118}', '\u{0119}', '\u{011A}',
        '\u{011B}', '\u{011E}', '\u{011F}', '\u{0122}', '\u{0123}', '\u{012A}', '\u{012B}',
        '\u{012E}', '\u{012F}', '\u{0130}', '\u{0131}', '\u{0136}', '\u{0137}', '\u{0139}',
        '\u{013A}', '\u{013B}', '\u{013C}', '\u{013D}', '\u{013E}', '\u{0141}', '\u{0142}',
        '\u{0143}', '\u{0144}', '\u{0145}', '\u{0146}', '\u{0147}', '\u{0148}', '\u{014C}',
        '\u{014D}', '\u{0150}', '\u{0151}', '\u{0152}', '\u{0153}', '\u{0154}', '\u{0155}',
        '\u{0156}', '\u{0157}', '\u{0158}', '\u{0159}', '\u{015A}', '\u{015B}', '\u{015E}',
        '\u{015F}', '\u{0160}', '\u{0161}', '\u{0162}', '\u{0163}', '\u{0164}', '\u{0165}',
        '\u{016A}', '\u{016B}', '\u{016E}', '\u{016F}', '\u{0170}', '\u{0171}', '\u{0172}',
        '\u{0173}', '\u{0178}', '\u{0179}', '\u{017A}', '\u{017B}', '\u{017C}', '\u{017D}',
        '\u{017E}', '\u{0192}', '\u{0218}', '\u{0219}', '\u{02C6}', '\u{02C7}', '\u{02D8}',
        '\u{02D9}', '\u{02DA}', '\u{02DB}', '\u{02DC}', '\u{02DD}', '\u{2013}', '\u{2014}',
        '\u{2018}', '\u{2019}', '\u{201A}', '\u{201C}', '\u{201D}', '\u{201E}', '\u{2020}',
        '\u{2021}', '\u{2022}', '\u{2026}', '\u{2030}', '\u{2039}', '\u{203A}', '\u{2044}',
        '\u{20AC}', '\u{2122}', '\u{2202}', '\u{2206}', '\u{2211}', '\u{2212}', '\u{221A}',
        '\u{2260}', '\u{2264}', '\u{2265}', '\u{25CA}', '\u{F6C3}', '\u{FB01}', '\u{FB02}',
    ];

#[rustfmt::skip]
    static HELVETICA_WIDTHS: [u16; 315] = [
        278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556,
        556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667,
        667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722,
        667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500,
        556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278,
        556, 500, 722, 500, 500, 500, 334, 260, 334, 584, 333, 556, 556, 556, 556, 260, 556,
        333, 737, 370, 556, 584, 737, 333, 400, 584, 333, 333, 333, 556, 537, 278, 333, 333,
        365, 556, 834, 834, 834, 611, 667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667,
        667, 278, 278, 278, 278, 722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722,
        722, 667, 667, 611, 556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278,
        278, 278, 278, 556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500,
        556, 500, 667, 556, 667, 556, 667, 556, 722, 500, 722, 500, 722, 643, 722, 556, 667,
        556, 667, 556, 667, 556, 667, 556, 778, 556, 778, 556, 278, 278, 278, 222, 278, 278,
        667, 500, 556, 222, 556, 222, 556, 299, 556, 222, 722, 556, 722, 556, 722, 556, 778,
        556, 778, 556, 1000, 944, 722, 333, 722, 333, 722, 333, 667, 500, 667, 500, 667, 500,
        611, 278, 611, 317, 722, 556, 722, 556, 722, 556, 722, 556, 667, 611, 500, 611, 500,
        611, 500, 556, 667, 500, 333, 333, 333, 333, 333, 333, 333, 333, 556, 1000, 222, 222,
        222, 333, 333, 333, 556, 556, 350, 1000, 1000, 333, 333, 167, 556, 1000, 476, 612, 600,
        584, 453, 549, 549, 549, 471, 250, 500, 500,
    ];

#[rustfmt::skip]
    static HELVETICA_BOLD_WIDTHS: [u16; 315] = [
        278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556,
        556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722,
        722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722,
        667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556,
        611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333,
        611, 556, 778, 556, 556, 500, 389, 280, 389, 584, 333, 556, 556, 556, 556, 280, 556,
        333, 737, 370, 556, 584, 737, 333, 400, 584, 333, 333, 333, 611, 556, 278, 333, 333,
        365, 556, 834, 834, 834, 611, 722, 722, 722, 722, 722, 722, 1000, 722, 667, 667, 667,
        667, 278, 278, 278, 278, 722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722,
        722, 667, 667, 611, 556, 556, 556, 556, 556, 556, 889, 556, 556, 556, 556, 556, 278,
        278, 278, 278, 611, 611, 611, 611, 611, 611, 611, 584, 611, 611, 611, 611, 611, 556,
        611, 556, 722, 556, 722, 556, 722, 556, 722, 556, 722, 556, 722, 743, 722, 611, 667,
        556, 667, 556, 667, 556, 667, 556, 778, 611, 778, 611, 278, 278, 278, 278, 278, 278,
        722, 556, 611, 278, 611, 278, 611, 400, 611, 278, 722, 611, 722, 611, 722, 611, 778,
        611, 778, 611, 1000, 944, 722, 389, 722, 389, 722, 389, 667, 556, 667, 556, 667, 556,
        611, 333, 611, 389, 722, 611, 722, 611, 722, 611, 722, 611, 667, 611, 500, 611, 500,
        611, 500, 556, 667, 556, 333, 333, 333, 333, 333, 333, 333, 333, 556, 1000, 278, 278,
        278, 500, 500, 500, 556, 556, 350, 1000, 1000, 333, 333, 167, 556, 1000, 494, 612, 600,
        584, 549, 549, 549, 549, 494, 250, 611, 611,
    ];

#[rustfmt::skip]
    static TIMES_ROMAN_WIDTHS: [u16; 315] = [
        250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278, 500,
        500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444, 921, 722,
        667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722, 556, 722, 667,
        556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500, 333, 444, 500, 444,
        500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500, 500, 500, 333, 389, 278,
        500, 500, 722, 500, 500, 444, 480, 200, 480, 541, 333, 500, 500, 500, 500, 200, 500,
        333, 760, 276, 500, 564, 760, 333, 400, 564, 300, 300, 333, 500, 453, 250, 333, 300,
        310, 500, 750, 750, 750, 444, 722, 722, 722, 722, 722, 722, 889, 667, 611, 611, 611,
        611, 333, 333, 333, 333, 722, 722, 722, 722, 722, 722, 722, 564, 722, 722, 722, 722,
        722, 722, 556, 500, 444, 444, 444, 444, 444, 444, 667, 444, 444, 444, 444, 444, 278,
        278, 278, 278, 500, 500, 500, 500, 500, 500, 500, 564, 500, 500, 500, 500, 500, 500,
        500, 500, 722, 444, 722, 444, 722, 444, 667, 444, 667, 444, 722, 588, 722, 500, 611,
        444, 611, 444, 611, 444, 611, 444, 722, 500, 722, 500, 333, 278, 333, 278, 333, 278,
        722, 500, 611, 278, 611, 278, 611, 344, 611, 278, 722, 500, 722, 500, 722, 500, 722,
        500, 722, 500, 889, 722, 667, 333, 667, 333, 667, 333, 556, 389, 556, 389, 556, 389,
        611, 278, 611, 326, 722, 500, 722, 500, 722, 500, 722, 500, 722, 611, 444, 611, 444,
        611, 444, 500, 556, 389, 333, 333, 333, 333, 333, 333, 333, 333, 500, 1000, 333, 333,
        333, 444, 444, 444, 500, 500, 350, 1000, 1000, 333, 333, 167, 500, 980, 476, 612, 600,
        564, 453, 549, 549, 549, 471, 250, 556, 556,
    ];

#[rustfmt::skip]
    static TIMES_BOLD_WIDTHS: [u16; 315] = [
        250, 333, 555, 500, 500, 1000, 833, 278, 333, 333, 500, 570, 250, 333, 250, 278, 500,
        500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500, 930, 722,
        667, 722, 722, 667, 611, 778, 778, 389, 500, 778, 667, 944, 722, 778, 611, 778, 722,
        556, 667, 722, 722, 1000, 722, 722, 667, 333, 278, 333, 581, 500, 333, 500, 556, 444,
        556, 444, 333, 500, 556, 278, 333, 556, 278, 833, 556, 500, 556, 556, 444, 389, 333,
        556, 500, 722, 500, 500, 444, 394, 220, 394, 520, 333, 500, 500, 500, 500, 220, 500,
        333, 747, 300, 500, 570, 747, 333, 400, 570, 300, 300, 333, 556, 540, 250, 333, 300,
        330, 500, 750, 750, 750, 500, 722, 722, 722, 722, 722, 722, 1000, 722, 667, 667, 667,
        667, 389, 389, 389, 389, 722, 722, 778, 778, 778, 778, 778, 570, 778, 722, 722, 722,
        722, 722, 611, 556, 500, 500, 500, 500, 500, 500, 722, 444, 444, 444, 444, 444, 278,
        278, 278, 278, 500, 556, 500, 500, 500, 500, 500, 570, 500, 556, 556, 556, 556, 500,
        556, 500, 722, 500, 722, 500, 722, 500, 722, 444, 722, 444, 722, 672, 722, 556, 667,
        444, 667, 444, 667, 444, 667, 444, 778, 500, 778, 500, 389, 278, 389, 278, 389, 278,
        778, 556, 667, 278, 667, 278, 667, 394, 667, 278, 722, 556, 722, 556, 722, 556, 778,
        500, 778, 500, 1000, 722, 722, 444, 722, 444, 722, 444, 556, 389, 556, 389, 556, 389,
        667, 333, 667, 416, 722, 556, 722, 556, 722, 556, 722, 556, 722, 667, 444, 667, 444,
        667, 444, 500, 556, 389, 333, 333, 333, 333, 333, 333, 333, 333, 500, 1000, 333, 333,
        333, 500, 500, 500, 500, 500, 350, 1000, 1000, 333, 333, 167, 500, 1000, 494, 612, 600,
        570, 549, 549, 549, 549, 494, 250, 556, 556,
    ];

#[rustfmt::skip]
    static TIMES_ITALIC_WIDTHS: [u16; 315] = [
        250, 333, 420, 500, 500, 833, 778, 214, 333, 333, 500, 675, 250, 333, 250, 278, 500,
        500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 675, 675, 675, 500, 920, 611,
        611, 667, 722, 611, 611, 722, 722, 333, 444, 667, 556, 833, 667, 722, 611, 722, 611,
        500, 556, 722, 611, 833, 611, 556, 556, 389, 278, 389, 422, 500, 333, 500, 500, 444,
        500, 444, 278, 500, 500, 278, 278, 444, 278, 722, 500, 500, 500, 500, 389, 389, 278,
        500, 444, 667, 444, 444, 389, 400, 275, 400, 541, 389, 500, 500, 500, 500, 275, 500,
        333, 760, 276, 500, 675, 760, 333, 400, 675, 300, 300, 333, 500, 523, 250, 333, 300,
        310, 500, 750, 750, 750, 500, 611, 611, 611, 611, 611, 611, 889, 667, 611, 611, 611,
        611, 333, 333, 333, 333, 722, 667, 722, 722, 722, 722, 722, 675, 722, 722, 722, 722,
        722, 556, 611, 500, 500, 500, 500, 500, 500, 500, 667, 444, 444, 444, 444, 444, 278,
        278, 278, 278, 500, 500, 500, 500, 500, 500, 500, 675, 500, 500, 500, 500, 500, 444,
        500, 444, 611, 500, 611, 500, 611, 500, 667, 444, 667, 444, 722, 544, 722, 500, 611,
        444, 611, 444, 611, 444, 611, 444, 722, 500, 722, 500, 333, 278, 333, 278, 333, 278,
        667, 444, 556, 278, 556, 278, 611, 300, 556, 278, 667, 500, 667, 500, 667, 500, 722,
        500, 722, 500, 944, 667, 611, 389, 611, 389, 611, 389, 500, 389, 500, 389, 500, 389,
        556, 278, 556, 300, 722, 500, 722, 500, 722, 500, 722, 500, 556, 556, 389, 556, 389,
        556, 389, 500, 500, 389, 333, 333, 333, 333, 333, 333, 333, 333, 500, 889, 333, 333,
        333, 556, 556, 556, 500, 500, 350, 889, 1000, 333, 333, 167, 500, 980, 476, 612, 600,
        675, 453, 549, 549, 549, 471, 250, 500, 500,
    ];

#[rustfmt::skip]
    static TIMES_BOLDITALIC_WIDTHS: [u16; 315] = [
        250, 389, 555, 500, 500, 833, 778, 278, 333, 333, 500, 570, 250, 333, 250, 278, 500,
        500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500, 832, 667,
        667, 667, 722, 667, 667, 722, 778, 389, 500, 667, 611, 889, 722, 722, 611, 722, 667,
        556, 611, 722, 667, 889, 667, 611, 611, 333, 278, 333, 570, 500, 333, 500, 500, 444,
        500, 444, 333, 500, 556, 278, 278, 500, 278, 778, 556, 500, 500, 500, 389, 389, 278,
        556, 444, 667, 500, 444, 389, 348, 220, 348, 570, 389, 500, 500, 500, 500, 220, 500,
        333, 747, 266, 500, 606, 747, 333, 400, 570, 300, 300, 333, 576, 500, 250, 333, 300,
        300, 500, 750, 750, 750, 500, 667, 667, 667, 667, 667, 667, 944, 667, 667, 667, 667,
        667, 389, 389, 389, 389, 722, 722, 722, 722, 722, 722, 722, 570, 722, 722, 722, 722,
        722, 611, 611, 500, 500, 500, 500, 500, 500, 500, 722, 444, 444, 444, 444, 444, 278,
        278, 278, 278, 500, 556, 500, 500, 500, 500, 500, 570, 500, 556, 556, 556, 556, 444,
        500, 444, 667, 500, 667, 500, 667, 500, 667, 444, 667, 444, 722, 608, 722, 500, 667,
        444, 667, 444, 667, 444, 667, 444, 722, 500, 722, 500, 389, 278, 389, 278, 389, 278,
        667, 500, 611, 278, 611, 278, 611, 382, 611, 278, 722, 556, 722, 556, 722, 556, 722,
        500, 722, 500, 944, 722, 667, 389, 667, 389, 667, 389, 556, 389, 556, 389, 556, 389,
        611, 278, 611, 366, 722, 556, 722, 556, 722, 556, 722, 556, 611, 611, 389, 611, 389,
        611, 389, 500, 556, 389, 333, 333, 333, 333, 333, 333, 333, 333, 500, 1000, 333, 333,
        333, 500, 500, 500, 500, 500, 350, 1000, 1000, 333, 333, 167, 500, 1000, 494, 612, 600,
        606, 549, 549, 549, 549, 494, 250, 556, 556,
    ];

#[rustfmt::skip]
    static SYMBOL_WIDTHS: [u16; 256] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 250, 333, 713, 500, 549, 833, 778, 439, 333, 333, 500, 549, 250, 549, 250, 278,
        500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 549, 549, 549, 444, 549,
        722, 667, 722, 612, 611, 763, 603, 722, 333, 631, 722, 686, 889, 722, 722, 768, 741,
        556, 592, 611, 690, 439, 768, 645, 795, 611, 333, 863, 333, 658, 500, 500, 631, 549,
        549, 494, 439, 521, 411, 603, 329, 603, 549, 549, 576, 521, 549, 549, 521, 549, 603,
        439, 576, 713, 686, 493, 686, 494, 480, 200, 480, 549, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 750, 620, 247, 549,
        167, 713, 500, 753, 753, 753, 753, 1042, 987, 603, 987, 603, 400, 549, 411, 549, 549,
        713, 494, 460, 549, 549, 549, 549, 1000, 603, 1000, 658, 823, 686, 795, 987, 768, 768,
        823, 768, 768, 713, 713, 713, 713, 713, 713, 713, 768, 713, 790, 790, 890, 823, 549,
        250, 713, 603, 603, 1042, 987, 603, 987, 603, 494, 329, 790, 790, 786, 713, 384, 384,
        384, 384, 384, 384, 494, 494, 494, 494, 0, 329, 274, 686, 686, 686, 384, 384, 384, 384,
        384, 384, 494, 494, 494, 0,
    ];

#[rustfmt::skip]
    static ZAPF_DINGBATS_WIDTHS: [u16; 256] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 278, 974, 961, 974, 980, 719, 789, 790, 791, 690, 960, 939, 549, 855, 911, 933,
        911, 945, 974, 755, 846, 762, 761, 571, 677, 763, 760, 759, 754, 494, 552, 537, 577,
        692, 786, 788, 788, 790, 793, 794, 816, 823, 789, 841, 823, 833, 816, 831, 923, 744,
        723, 749, 790, 792, 695, 776, 768, 792, 759, 707, 708, 682, 701, 826, 815, 789, 789,
        707, 687, 696, 689, 786, 787, 713, 791, 785, 791, 873, 761, 762, 762, 759, 759, 892,
        892, 788, 784, 438, 138, 277, 415, 392, 392, 668, 668, 0, 390, 390, 317, 317, 276, 276,
        509, 509, 410, 410, 234, 234, 334, 334, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 732, 544, 544, 910, 667, 760, 760, 776, 595, 694, 626, 788, 788, 788, 788, 788,
        788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788,
        788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788,
        788, 894, 838, 1016, 458, 748, 924, 748, 918, 927, 928, 928, 834, 873, 828, 924, 924,
        917, 930, 931, 463, 883, 836, 836, 867, 867, 696, 696, 874, 0, 874, 760, 946, 771, 865,
        771, 888, 967, 888, 831, 873, 927, 970, 918, 0,
    ];

/// One font's decoding state: a ToUnicode CMap (authoritative whenever
/// present - it exists precisely because the byte codes are custom)
/// plus a 256-entry base table (WinAnsi, MacRoman, or either with
/// `/Differences` applied) covering a simple font's codes the CMap
/// doesn't map, and its glyph advances, which place each string it
/// shows (see `TextLayout`).
struct PdfFont {
    cmap: HashMap<Vec<u8>, String>,
    table: [String; 256],
    width: CodeWidth,
    advances: Advances,
    /// For an `Identity-V` font, how far each glyph moves the text
    /// position *down*, per unit of font size: vertical writing
    /// (ISO 32000-1 9.7.4.3). The descendant's `/DW2` second entry,
    /// negated, or 1 (its default of -1000). `None` writes across.
    vertical: Option<f64>,
}

impl PdfFont {
    /// Decodes one content-stream string's raw bytes, returning the
    /// text and how many codes had no Unicode mapping (each read as
    /// U+FFFD), for `columns_from_pdf` to disclose. A simple font's
    /// codes are single bytes: ToUnicode first (longest match, 4 down
    /// to 1 byte), else the base table. A composite font's codes never
    /// go through that single-byte table: an Identity code is exactly
    /// two bytes, and one its ToUnicode doesn't map is a single U+FFFD,
    /// never the two unrelated single-byte guesses (typically a NUL and
    /// a Latin-1 letter) this used to produce. (Page text goes through
    /// `layout_glyphs`, which splits codes the same way.)
    #[cfg(test)]
    fn decode(&self, bytes: &[u8]) -> (String, usize) {
        let mut out = String::new();
        let mut unmapped = 0;
        self.each_code(bytes, |_, text| {
            unmapped += usize::from(text == "\u{FFFD}");
            out.push_str(text);
        });
        (expand_latin_ligatures(out), unmapped)
    }

    /// Splits `bytes` into this font's codes (see `decode`), calling
    /// `f` with each code and its text.
    fn each_code(&self, bytes: &[u8], mut f: impl FnMut(&[u8], &str)) {
        if self.width == CodeWidth::Two {
            for code in bytes.chunks(2) {
                f(code, self.cmap.get(code).map_or("\u{FFFD}", String::as_str));
            }
            return;
        }
        let mut i = 0;
        while i < bytes.len() {
            let mut matched: Option<(&str, usize)> = None;
            for len in (1..=4.min(bytes.len() - i)).rev() {
                if let Some(s) = self.cmap.get(&bytes[i..i + len]) {
                    matched = Some((s.as_str(), len));
                    break;
                }
            }
            let (text, len) = match matched {
                Some(m) => m,
                None if self.width == CodeWidth::Variable => ("\u{FFFD}", 1),
                None => (self.table[bytes[i] as usize].as_str(), 1),
            };
            f(&bytes[i..i + len], text);
            i += len;
        }
    }

    /// Walks one shown string glyph by glyph, calling `f` with each
    /// code's text, where the glyph starts (its offset along the
    /// baseline from the string's origin) and how far its ink reaches
    /// (its advance), both in unscaled text space units. Returns how far
    /// the whole string moves the text position (ISO 32000-1 9.4.4:
    /// each glyph's advance times the font size, plus character
    /// spacing, plus word spacing for a single-byte code 32, all times
    /// horizontal scaling) and how many codes read as U+FFFD.
    fn layout_glyphs(
        &self,
        bytes: &[u8],
        state: &TextState,
        mut f: impl FnMut(&str, f64, f64),
    ) -> (f64, usize) {
        let mut pen = 0.0;
        let mut unmapped = 0;
        self.each_code(bytes, |code, text| {
            unmapped += usize::from(text == "\u{FFFD}");
            let word = if code == b" " {
                state.word_spacing
            } else {
                0.0
            };
            // Vertical writing moves down by the vertical advance,
            // unscaled by `Tz` (ISO 32000-1 9.4.4).
            if let Some(v) = self.vertical {
                let ink = v * state.size;
                f(text, pen, ink);
                pen += ink + state.char_spacing + word;
                return;
            }
            let ink = self.advances.width(code, self.width) * state.size * state.h_scale;
            f(text, pen, ink);
            pen += ink + (state.char_spacing + word) * state.h_scale;
        });
        (pen, unmapped)
    }
}

/// Appends `text` to `out`, expanding the seven Latin presentation-form ligatures (U+FB00-U+FB06,
/// `ﬀ ﬁ ﬂ ﬃ ﬄ ﬅ ﬆ`) into their letters - exactly Unicode's own NFKC
/// mapping for them (UnicodeData.txt marks each a `<compat>`
/// decomposition; checked against Python's `unicodedata`), and what
/// PDFium's text extraction does. Glyph names still resolve to the
/// ligature itself (`fi` is U+FB01 in the AGL); only the extracted text
/// is normalized, because as data `ﬁnance` defeats search,
/// de-duplication, and this tool's own type detection (an e-mail
/// address containing U+FB01 is no longer an e-mail address). Against
/// PDFium this was the single largest systematic difference in the
/// real corpus - about 11,000 characters across 24 files.
fn push_expanding_ligatures(out: &mut String, text: &str) {
    if !text.chars().any(|c| ('\u{FB00}'..='\u{FB06}').contains(&c)) {
        out.push_str(text);
        return;
    }
    for c in text.chars() {
        match c {
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
            c => out.push(c),
        }
    }
}

/// `push_expanding_ligatures` into a fresh string.
#[cfg(test)]
fn expand_latin_ligatures(text: String) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    push_expanding_ligatures(&mut out, &text);
    out
}

/// The built-in encodings of the two symbolic standard 14 fonts,
    /// Symbol and ZapfDingbats (ISO 32000-1 Annex D.5 and D.6), code to
    /// glyph name - the base an unembedded `/BaseFont /Symbol` or
    /// `/ZapfDingbats` font uses when its `/Encoding` names none (Table
    /// 114: a symbolic font's own built-in encoding, which for these two
    /// is fixed and published rather than read from a program). Generated
    /// from Adobe's Core 14 AFM files (the `C code ; ... N name ;`
    /// entries of `Symbol.afm` and `ZapfDingbats.afm`) and checked
    /// identical, code for code, to Unicode's own vendor mappings for the
    /// same encodings (`MAPPINGS/VENDORS/ADOBE/symbol.txt`,
    /// `zdingbat.txt`).
    #[rustfmt::skip]
    const SYMBOL_ENCODING: [Option<&'static [u8]>; 256] = [
        None, None, None, None, None, None, None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None, None, None, None, None, None, None,
        None, None, None, None, Some(b"space"), Some(b"exclam"), Some(b"universal"),
        Some(b"numbersign"), Some(b"existential"), Some(b"percent"), Some(b"ampersand"),
        Some(b"suchthat"), Some(b"parenleft"), Some(b"parenright"), Some(b"asteriskmath"),
        Some(b"plus"), Some(b"comma"), Some(b"minus"), Some(b"period"), Some(b"slash"),
        Some(b"zero"), Some(b"one"), Some(b"two"), Some(b"three"), Some(b"four"),
        Some(b"five"), Some(b"six"), Some(b"seven"), Some(b"eight"), Some(b"nine"),
        Some(b"colon"), Some(b"semicolon"), Some(b"less"), Some(b"equal"), Some(b"greater"),
        Some(b"question"), Some(b"congruent"), Some(b"Alpha"), Some(b"Beta"), Some(b"Chi"),
        Some(b"Delta"), Some(b"Epsilon"), Some(b"Phi"), Some(b"Gamma"), Some(b"Eta"),
        Some(b"Iota"), Some(b"theta1"), Some(b"Kappa"), Some(b"Lambda"), Some(b"Mu"),
        Some(b"Nu"), Some(b"Omicron"), Some(b"Pi"), Some(b"Theta"), Some(b"Rho"),
        Some(b"Sigma"), Some(b"Tau"), Some(b"Upsilon"), Some(b"sigma1"), Some(b"Omega"),
        Some(b"Xi"), Some(b"Psi"), Some(b"Zeta"), Some(b"bracketleft"), Some(b"therefore"),
        Some(b"bracketright"), Some(b"perpendicular"), Some(b"underscore"),
        Some(b"radicalex"), Some(b"alpha"), Some(b"beta"), Some(b"chi"), Some(b"delta"),
        Some(b"epsilon"), Some(b"phi"), Some(b"gamma"), Some(b"eta"), Some(b"iota"),
        Some(b"phi1"), Some(b"kappa"), Some(b"lambda"), Some(b"mu"), Some(b"nu"),
        Some(b"omicron"), Some(b"pi"), Some(b"theta"), Some(b"rho"), Some(b"sigma"),
        Some(b"tau"), Some(b"upsilon"), Some(b"omega1"), Some(b"omega"), Some(b"xi"),
        Some(b"psi"), Some(b"zeta"), Some(b"braceleft"), Some(b"bar"), Some(b"braceright"),
        Some(b"similar"), None, None, None, None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None, Some(b"Euro"), Some(b"Upsilon1"),
        Some(b"minute"), Some(b"lessequal"), Some(b"fraction"), Some(b"infinity"),
        Some(b"florin"), Some(b"club"), Some(b"diamond"), Some(b"heart"), Some(b"spade"),
        Some(b"arrowboth"), Some(b"arrowleft"), Some(b"arrowup"), Some(b"arrowright"),
        Some(b"arrowdown"), Some(b"degree"), Some(b"plusminus"), Some(b"second"),
        Some(b"greaterequal"), Some(b"multiply"), Some(b"proportional"),
        Some(b"partialdiff"), Some(b"bullet"), Some(b"divide"), Some(b"notequal"),
        Some(b"equivalence"), Some(b"approxequal"), Some(b"ellipsis"), Some(b"arrowvertex"),
        Some(b"arrowhorizex"), Some(b"carriagereturn"), Some(b"aleph"), Some(b"Ifraktur"),
        Some(b"Rfraktur"), Some(b"weierstrass"), Some(b"circlemultiply"),
        Some(b"circleplus"), Some(b"emptyset"), Some(b"intersection"), Some(b"union"),
        Some(b"propersuperset"), Some(b"reflexsuperset"), Some(b"notsubset"),
        Some(b"propersubset"), Some(b"reflexsubset"), Some(b"element"), Some(b"notelement"),
        Some(b"angle"), Some(b"gradient"), Some(b"registerserif"), Some(b"copyrightserif"),
        Some(b"trademarkserif"), Some(b"product"), Some(b"radical"), Some(b"dotmath"),
        Some(b"logicalnot"), Some(b"logicaland"), Some(b"logicalor"), Some(b"arrowdblboth"),
        Some(b"arrowdblleft"), Some(b"arrowdblup"), Some(b"arrowdblright"),
        Some(b"arrowdbldown"), Some(b"lozenge"), Some(b"angleleft"), Some(b"registersans"),
        Some(b"copyrightsans"), Some(b"trademarksans"), Some(b"summation"),
        Some(b"parenlefttp"), Some(b"parenleftex"), Some(b"parenleftbt"),
        Some(b"bracketlefttp"), Some(b"bracketleftex"), Some(b"bracketleftbt"),
        Some(b"bracelefttp"), Some(b"braceleftmid"), Some(b"braceleftbt"), Some(b"braceex"),
        None, Some(b"angleright"), Some(b"integral"), Some(b"integraltp"),
        Some(b"integralex"), Some(b"integralbt"), Some(b"parenrighttp"),
        Some(b"parenrightex"), Some(b"parenrightbt"), Some(b"bracketrighttp"),
        Some(b"bracketrightex"), Some(b"bracketrightbt"), Some(b"bracerighttp"),
        Some(b"bracerightmid"), Some(b"bracerightbt"), None,
    ];

/// See `SYMBOL_ENCODING`. Its names (`a1`..`a191`) only mean anything
    /// in a ZapfDingbats font, so they resolve through
    /// `ZAPF_DINGBATS_GLYPHS`, never the AGL.
    #[rustfmt::skip]
    const ZAPF_DINGBATS_ENCODING: [Option<&'static [u8]>; 256] = [
        None, None, None, None, None, None, None, None, None, None, None, None, None, None,
        None, None, None, None, None, None, None, None, None, None, None, None, None, None,
        None, None, None, None, Some(b"space"), Some(b"a1"), Some(b"a2"), Some(b"a202"),
        Some(b"a3"), Some(b"a4"), Some(b"a5"), Some(b"a119"), Some(b"a118"), Some(b"a117"),
        Some(b"a11"), Some(b"a12"), Some(b"a13"), Some(b"a14"), Some(b"a15"), Some(b"a16"),
        Some(b"a105"), Some(b"a17"), Some(b"a18"), Some(b"a19"), Some(b"a20"), Some(b"a21"),
        Some(b"a22"), Some(b"a23"), Some(b"a24"), Some(b"a25"), Some(b"a26"), Some(b"a27"),
        Some(b"a28"), Some(b"a6"), Some(b"a7"), Some(b"a8"), Some(b"a9"), Some(b"a10"),
        Some(b"a29"), Some(b"a30"), Some(b"a31"), Some(b"a32"), Some(b"a33"), Some(b"a34"),
        Some(b"a35"), Some(b"a36"), Some(b"a37"), Some(b"a38"), Some(b"a39"), Some(b"a40"),
        Some(b"a41"), Some(b"a42"), Some(b"a43"), Some(b"a44"), Some(b"a45"), Some(b"a46"),
        Some(b"a47"), Some(b"a48"), Some(b"a49"), Some(b"a50"), Some(b"a51"), Some(b"a52"),
        Some(b"a53"), Some(b"a54"), Some(b"a55"), Some(b"a56"), Some(b"a57"), Some(b"a58"),
        Some(b"a59"), Some(b"a60"), Some(b"a61"), Some(b"a62"), Some(b"a63"), Some(b"a64"),
        Some(b"a65"), Some(b"a66"), Some(b"a67"), Some(b"a68"), Some(b"a69"), Some(b"a70"),
        Some(b"a71"), Some(b"a72"), Some(b"a73"), Some(b"a74"), Some(b"a203"), Some(b"a75"),
        Some(b"a204"), Some(b"a76"), Some(b"a77"), Some(b"a78"), Some(b"a79"), Some(b"a81"),
        Some(b"a82"), Some(b"a83"), Some(b"a84"), Some(b"a97"), Some(b"a98"), Some(b"a99"),
        Some(b"a100"), None, Some(b"a89"), Some(b"a90"), Some(b"a93"), Some(b"a94"),
        Some(b"a91"), Some(b"a92"), Some(b"a205"), Some(b"a85"), Some(b"a206"),
        Some(b"a86"), Some(b"a87"), Some(b"a88"), Some(b"a95"), Some(b"a96"), None, None,
        None, None, None, None, None, None, None, None, None, None, None, None, None, None,
        None, None, None, Some(b"a101"), Some(b"a102"), Some(b"a103"), Some(b"a104"),
        Some(b"a106"), Some(b"a107"), Some(b"a108"), Some(b"a112"), Some(b"a111"),
        Some(b"a110"), Some(b"a109"), Some(b"a120"), Some(b"a121"), Some(b"a122"),
        Some(b"a123"), Some(b"a124"), Some(b"a125"), Some(b"a126"), Some(b"a127"),
        Some(b"a128"), Some(b"a129"), Some(b"a130"), Some(b"a131"), Some(b"a132"),
        Some(b"a133"), Some(b"a134"), Some(b"a135"), Some(b"a136"), Some(b"a137"),
        Some(b"a138"), Some(b"a139"), Some(b"a140"), Some(b"a141"), Some(b"a142"),
        Some(b"a143"), Some(b"a144"), Some(b"a145"), Some(b"a146"), Some(b"a147"),
        Some(b"a148"), Some(b"a149"), Some(b"a150"), Some(b"a151"), Some(b"a152"),
        Some(b"a153"), Some(b"a154"), Some(b"a155"), Some(b"a156"), Some(b"a157"),
        Some(b"a158"), Some(b"a159"), Some(b"a160"), Some(b"a161"), Some(b"a163"),
        Some(b"a164"), Some(b"a196"), Some(b"a165"), Some(b"a192"), Some(b"a166"),
        Some(b"a167"), Some(b"a168"), Some(b"a169"), Some(b"a170"), Some(b"a171"),
        Some(b"a172"), Some(b"a173"), Some(b"a162"), Some(b"a174"), Some(b"a175"),
        Some(b"a176"), Some(b"a177"), Some(b"a178"), Some(b"a179"), Some(b"a193"),
        Some(b"a180"), Some(b"a199"), Some(b"a181"), Some(b"a200"), Some(b"a182"), None,
        Some(b"a201"), Some(b"a183"), Some(b"a184"), Some(b"a197"), Some(b"a185"),
        Some(b"a194"), Some(b"a198"), Some(b"a186"), Some(b"a195"), Some(b"a187"),
        Some(b"a188"), Some(b"a189"), Some(b"a190"), Some(b"a191"), None,
    ];

/// Fills a 256-entry table from a base encoding (the same loop at
/// every WinAnsi/MacRoman site in `build_font`, factored once).
fn fill_base_table(table: &mut [String; 256], macroman: bool) {
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = if macroman {
            macroman_decode(i as u8).to_string()
        } else {
            winansi_decode(i as u8).to_string()
        };
    }
}

/// Fills a 256-entry table from Adobe StandardEncoding - kept as its
/// own function rather than a third `fill_base_table` branch since
/// it's reached from exactly one place (a nonsymbolic font with no
/// `/Encoding` entry at all, see `build_font`), not threaded through
/// every WinAnsi/MacRoman call site the way that function already is.
fn fill_standard_table(table: &mut [String; 256]) {
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = STANDARD_ENCODING[i]
            .and_then(glyph_to_string)
            .unwrap_or_else(|| "\u{FFFD}".to_string());
    }
}

/// Where a simple font's base encoding comes from when its
/// `/Encoding` names none - see `implicit_base_encoding`.
enum ImplicitBase {
    /// A built-in encoding, code to glyph name (`None` for an
    /// unassigned code): the embedded Type 1 / CFF program's own, or
    /// a symbolic standard 14 font's published one. The label names
    /// which, for the disclosed reason when a shown code misses.
    Program(Vec<Option<Vec<u8>>>, &'static str),
    /// Adobe StandardEncoding (`STANDARD_ENCODING`).
    Standard,
    /// Nothing this reader can take a base from. The text is appended
    /// to the disclosed reason (empty when there's nothing to add).
    Unknown(String),
}

/// ISO 32000-1's implicit base encoding for a simple font whose
/// `/Encoding` names no base (either no `/Encoding` at all, or a
/// `/Differences` dictionary without `/BaseEncoding`): an embedded
/// Type 1 or CFF (`Type1C`) program's own built-in encoding when there
/// is one (9.6.6.2 and Table 114 - the only authority for a symbolic
/// font); the published built-in encoding of an unembedded Symbol or
/// ZapfDingbats standard font (Annex D.5/D.6); otherwise
/// StandardEncoding for a nonsymbolic font (Table
/// 114's rule for an unembedded font, and 9.6.6.4's for TrueType,
/// whose undefined entries fill from StandardEncoding). An embedded
/// Type 1/CFF program whose encoding can't be read is `Unknown`, not
/// StandardEncoding: its real base exists, it just can't be read.
fn implicit_base_encoding(
    reader: &mut PdfReader,
    dict: &BTreeMap<Vec<u8>, PdfObj>,
    path: &Path,
) -> Result<ImplicitBase> {
    Ok(match embedded_program_encoding(reader, dict, path) {
        ProgramEncoding::Names(names) => {
            ImplicitBase::Program(names, "its embedded font program's built-in encoding")
        }
        ProgramEncoding::Unreadable(why) => ImplicitBase::Unknown(format!(
            " - its embedded font program's built-in encoding couldn't be read: {why}"
        )),
        ProgramEncoding::NotEmbedded => match standard_symbolic_encoding(dict) {
            Some((names, label)) => ImplicitBase::Program(
                names.iter().map(|name| name.map(<[u8]>::to_vec)).collect(),
                label,
            ),
            None if font_is_symbolic(reader, dict, path)? => ImplicitBase::Unknown(String::new()),
            None => ImplicitBase::Standard,
        },
    })
}

/// A font dictionary's `/BaseFont` name without its subset tag - the
/// six uppercase letters and `+` a subsetted font's name starts with
/// (ISO 32000-1 9.6.4).
fn base_font_name(dict: &BTreeMap<Vec<u8>, PdfObj>) -> Option<&[u8]> {
    let Some(PdfObj::Name(name)) = dict.get(b"BaseFont".as_slice()) else {
        return None;
    };
    Some(match name.get(..7) {
        Some([tag @ .., b'+']) if tag.iter().all(u8::is_ascii_uppercase) => &name[7..],
        _ => name,
    })
}

/// The published built-in encoding of an unembedded symbolic
/// standard 14 font - a `/Type1` whose `/BaseFont` is exactly
/// `Symbol` or `ZapfDingbats` - with the label `build_font` discloses.
/// Only reached with no embedded program, so a subset-tagged name
/// (which means an embedded one) never gets here.
fn standard_symbolic_encoding(
    dict: &BTreeMap<Vec<u8>, PdfObj>,
) -> Option<(&'static [Option<&'static [u8]>; 256], &'static str)> {
    if !matches!(dict.get(b"Subtype".as_slice()), Some(PdfObj::Name(s)) if s == b"Type1") {
        return None;
    }
    match dict.get(b"BaseFont".as_slice()) {
        Some(PdfObj::Name(n)) if n == b"Symbol" => Some((
            &SYMBOL_ENCODING,
            "the standard Symbol font's built-in encoding",
        )),
        Some(PdfObj::Name(n)) if n == b"ZapfDingbats" => Some((
            &ZAPF_DINGBATS_ENCODING,
            "the standard ZapfDingbats font's built-in encoding",
        )),
        _ => None,
    }
}

/// What `embedded_program_encoding` found.
enum ProgramEncoding {
    /// No embedded Type 1 / CFF program: unembedded, or a TrueType,
    /// OpenType, or CID-keyed program, none of which carries a
    /// code-to-glyph-name vector.
    NotEmbedded,
    /// Code to glyph name, straight from the program.
    Names(Vec<Option<Vec<u8>>>),
    /// A program is there, but its encoding couldn't be read.
    Unreadable(String),
}

/// Reads the built-in encoding of a font's embedded Type 1
/// (`/FontFile`) or CFF (`/FontFile3 /Subtype /Type1C`) program.
/// Never fails the caller: the font file failing to resolve or decode
/// (an unsupported filter, a broken stream) is just one more reason
/// the encoding can't be read, so it can never cost a page that
/// doesn't need this at all.
fn embedded_program_encoding(
    reader: &mut PdfReader,
    dict: &BTreeMap<Vec<u8>, PdfObj>,
    path: &Path,
) -> ProgramEncoding {
    let Some(desc) = dict.get(b"FontDescriptor".as_slice()) else {
        return ProgramEncoding::NotEmbedded;
    };
    let Ok(PdfObj::Dict(desc)) = reader.resolve(desc, 0, path) else {
        return ProgramEncoding::NotEmbedded;
    };
    let (key, cff): (&[u8], bool) = if desc.contains_key(b"FontFile".as_slice()) {
        (b"FontFile", false)
    } else if desc.contains_key(b"FontFile3".as_slice()) {
        (b"FontFile3", true)
    } else {
        return ProgramEncoding::NotEmbedded;
    };
    let (sdict, data) = match reader.resolve(&desc[key], 0, path) {
        Ok(PdfObj::Stream { dict, data }) => (dict, data),
        Ok(_) => {
            return ProgramEncoding::Unreadable(format!(
                "its /{} is not a stream",
                String::from_utf8_lossy(key)
            ));
        }
        Err(e) => return ProgramEncoding::Unreadable(e.to_string()),
    };
    let names = if cff {
        if sdict.get(b"Subtype".as_slice()) != Some(&PdfObj::Name(b"Type1C".to_vec())) {
            return ProgramEncoding::NotEmbedded;
        }
        cff_builtin_encoding(&data)
    } else {
        let length1 = sdict
            .get(b"Length1".as_slice())
            .and_then(|l| reader.resolve(l, 0, path).ok())
            .and_then(|l| l.as_int())
            .and_then(|l| usize::try_from(l).ok());
        type1_builtin_encoding(&data, length1).map(Some)
    };
    match names {
        Ok(Some(names)) => ProgramEncoding::Names(names),
        Ok(None) => ProgramEncoding::NotEmbedded,
        Err(e) => ProgramEncoding::Unreadable(e.to_string()),
    }
}

/// One token of a Type 1 font program's cleartext PostScript - only
/// the shapes `type1_builtin_encoding` needs to tell apart.
#[derive(PartialEq)]
enum PsToken<'a> {
    /// `/Name` (without the slash).
    Name(&'a [u8]),
    Int(i64),
    /// Any other executable token, or a single delimiter byte.
    Word(&'a [u8]),
}

/// Splits PostScript source into tokens, skipping `%` comments,
/// `(...)` strings (nested parentheses and backslash escapes
/// included), and `<...>` hex strings - so an `/Encoding` that only
/// appears inside a copyright notice or a comment is never mistaken
/// for the real one.
fn ps_tokens(src: &[u8]) -> Vec<PsToken<'_>> {
    let is_delim = |b: u8| b"()<>[]{}/%".contains(&b) || b.is_ascii_whitespace() || b == 0;
    let mut out = Vec::new();
    let mut i = 0;
    while i < src.len() {
        match src[i] {
            b if b.is_ascii_whitespace() || b == 0 => i += 1,
            b'%' => {
                while i < src.len() && src[i] != b'\n' && src[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                let mut depth = 0usize;
                while i < src.len() {
                    match src[i] {
                        b'\\' => i += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
            }
            b'<' if src.get(i + 1) == Some(&b'<') => {
                out.push(PsToken::Word(&src[i..i + 2]));
                i += 2;
            }
            b'<' => {
                while i < src.len() && src[i] != b'>' {
                    i += 1;
                }
                i += 1;
            }
            b'/' => {
                let start = i + 1;
                i = start;
                while i < src.len() && !is_delim(src[i]) {
                    i += 1;
                }
                out.push(PsToken::Name(&src[start..i]));
            }
            b'[' | b']' | b'{' | b'}' | b')' | b'>' => {
                out.push(PsToken::Word(&src[i..i + 1]));
                i += 1;
            }
            _ => {
                let start = i;
                while i < src.len() && !is_delim(src[i]) {
                    i += 1;
                }
                let word = &src[start..i];
                match std::str::from_utf8(word)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    Some(n) => out.push(PsToken::Int(n)),
                    None => out.push(PsToken::Word(word)),
                }
            }
        }
    }
    out
}

/// The built-in encoding a Type 1 font program declares in its own
/// cleartext portion (everything before `eexec`, which a PDF's
/// `/FontFile` stream records as `/Length1`): either
/// `/Encoding StandardEncoding def`, or a custom 256-entry vector
/// filled by `dup <code> /<glyph> put` entries up to the `def` that
/// ends it. Only the cleartext is read - the encrypted private
/// portion carries glyph outlines, never the encoding.
fn type1_builtin_encoding(data: &[u8], length1: Option<usize>) -> Result<Vec<Option<Vec<u8>>>> {
    let clear: &[u8] = if data.starts_with(&[0x80, 0x01]) && data.len() >= 6 {
        // A PFB segment header (marker, type 1 = ASCII, u32 length) -
        // not what the spec calls for inside a PDF, but real.
        let len = u32::from_le_bytes([data[2], data[3], data[4], data[5]]) as usize;
        &data[6..data.len().min(6 + len)]
    } else {
        let end = length1
            .filter(|&n| n > 0 && n <= data.len())
            .or_else(|| data.windows(5).position(|w| w == b"eexec"))
            .unwrap_or(data.len());
        &data[..end]
    };
    let tokens = ps_tokens(clear);
    let start = tokens
        .iter()
        .position(|t| *t == PsToken::Name(b"Encoding"))
        .ok_or_else(|| anyhow!("its Type 1 program declares no /Encoding"))?;
    let rest = &tokens[start + 1..];
    let mut names: Vec<Option<Vec<u8>>> = vec![None; 256];
    if rest.first() == Some(&PsToken::Word(b"StandardEncoding")) {
        for (slot, name) in names.iter_mut().zip(STANDARD_ENCODING.iter()) {
            *slot = name.map(<[u8]>::to_vec);
        }
        return Ok(names);
    }
    let mut entries = 0usize;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == PsToken::Word(b"def") {
            break;
        }
        if let [
            PsToken::Word(b"dup"),
            PsToken::Int(code),
            PsToken::Name(glyph),
            PsToken::Word(b"put"),
            ..,
        ] = &rest[i..]
            && let Ok(code) = u8::try_from(*code)
        {
            names[code as usize] = (*glyph != b".notdef").then(|| glyph.to_vec());
            entries += 1;
            i += 4;
            continue;
        }
        i += 1;
    }
    if entries == 0 {
        bail!("its Type 1 program's /Encoding isn't StandardEncoding or a dup/put vector");
    }
    Ok(names)
}

/// One CFF INDEX (Adobe Technical Note #5176, section 5) at `pos`: the
/// byte range of each item, and where the INDEX ends. Every offset is
/// bounds-checked, so a truncated or hostile program is an error,
/// never a panic or an out-of-range slice.
fn cff_index(data: &[u8], pos: usize) -> Result<(Vec<(usize, usize)>, usize)> {
    let byte = |p: usize| {
        data.get(p)
            .copied()
            .ok_or_else(|| anyhow!("its CFF program ends inside an INDEX"))
    };
    let count = usize::from(byte(pos)?) << 8 | usize::from(byte(pos + 1)?);
    if count == 0 {
        return Ok((Vec::new(), pos + 2));
    }
    let off_size = usize::from(byte(pos + 2)?);
    if !(1..=4).contains(&off_size) {
        bail!("its CFF program has an INDEX with offset size {off_size}");
    }
    let offsets_at = pos + 3;
    let offset = |i: usize| -> Result<usize> {
        let mut v = 0usize;
        for k in 0..off_size {
            v = v << 8 | usize::from(byte(offsets_at + i * off_size + k)?);
        }
        Ok(v)
    };
    // Offsets count from 1, relative to the byte before the data.
    let base = offsets_at + (count + 1) * off_size - 1;
    let mut items = Vec::with_capacity(count);
    let mut prev = offset(0)?;
    for i in 1..=count {
        let next = offset(i)?;
        if prev == 0 || next < prev || base + next > data.len() {
            bail!("its CFF program has a malformed INDEX");
        }
        items.push((base + prev, base + next));
        prev = next;
    }
    Ok((items, base + prev))
}

/// A CFF DICT's operators and their operands (section 4). Only
/// integer operands are kept - real numbers (`FontMatrix` and the
/// like) are consumed and recorded as 0, since nothing here reads
/// them. Two-byte operators are keyed as `1200 + second byte`
/// (`12 30`, ROS, is 1230).
fn cff_dict(bytes: &[u8]) -> Result<HashMap<u16, Vec<i64>>> {
    let byte = |p: usize| {
        bytes
            .get(p)
            .copied()
            .ok_or_else(|| anyhow!("its CFF program ends inside a DICT"))
    };
    let mut out = HashMap::new();
    let mut operands = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        match b0 {
            0..=21 => {
                let op = if b0 == 12 {
                    i += 1;
                    1200 + u16::from(byte(i)?)
                } else {
                    u16::from(b0)
                };
                i += 1;
                out.insert(op, std::mem::take(&mut operands));
            }
            28 => {
                operands.push(i64::from(i16::from_be_bytes([byte(i + 1)?, byte(i + 2)?])));
                i += 3;
            }
            29 => {
                operands.push(i64::from(i32::from_be_bytes([
                    byte(i + 1)?,
                    byte(i + 2)?,
                    byte(i + 3)?,
                    byte(i + 4)?,
                ])));
                i += 5;
            }
            30 => {
                // A real: nibbles up to and including an 0xF nibble.
                i += 1;
                loop {
                    let b = byte(i)?;
                    i += 1;
                    if b >> 4 == 0xF || b & 0xF == 0xF {
                        break;
                    }
                }
                operands.push(0);
            }
            32..=246 => {
                operands.push(i64::from(b0) - 139);
                i += 1;
            }
            247..=250 => {
                operands.push((i64::from(b0) - 247) * 256 + i64::from(byte(i + 1)?) + 108);
                i += 2;
            }
            251..=254 => {
                operands.push(-(i64::from(b0) - 251) * 256 - i64::from(byte(i + 1)?) - 108);
                i += 2;
            }
            _ => bail!("its CFF program has a reserved DICT byte {b0}"),
        }
    }
    Ok(out)
}

/// The built-in encoding of a CFF (`/FontFile3 /Subtype /Type1C`)
/// program: its Top DICT's `Encoding` table (predefined Standard, or
/// a custom format 0/1 table plus optional supplements), mapping
/// codes to glyph IDs, and its `charset` table, mapping glyph IDs to
/// string IDs (SIDs) - a SID below 391 names one of
/// `CFF_STANDARD_STRINGS`, anything above indexes the font's own
/// String INDEX. `Ok(None)` for a CID-keyed program (`ROS` in the Top
/// DICT), which has no encoding vector at all. The predefined Expert
/// encoding and charsets aren't supported - they're errors, never
/// guessed at. No charstring (glyph outline) is ever parsed.
fn cff_builtin_encoding(data: &[u8]) -> Result<Option<Vec<Option<Vec<u8>>>>> {
    let byte = |p: usize| {
        data.get(p)
            .copied()
            .ok_or_else(|| anyhow!("its CFF program ends early"))
    };
    let card16 =
        |p: usize| -> Result<usize> { Ok(usize::from(byte(p)?) << 8 | usize::from(byte(p + 1)?)) };
    let (fonts, pos) = cff_index(data, usize::from(byte(2)?))?;
    if fonts.is_empty() {
        bail!("its CFF program has no font");
    }
    let (top_dicts, pos) = cff_index(data, pos)?;
    let (strings, _) = cff_index(data, pos)?;
    let &(top_start, top_end) = top_dicts
        .first()
        .ok_or_else(|| anyhow!("its CFF program has no Top DICT"))?;
    let top = cff_dict(&data[top_start..top_end])?;
    if top.contains_key(&1230) {
        return Ok(None);
    }
    let offset_of = |op: u16| -> Result<Option<usize>> {
        match top.get(&op).and_then(|v| v.last()) {
            None => Ok(None),
            Some(&v) => usize::try_from(v)
                .map(Some)
                .map_err(|_| anyhow!("its CFF program has a negative table offset")),
        }
    };
    let charstrings =
        offset_of(17)?.ok_or_else(|| anyhow!("its CFF program has no CharStrings"))?;
    let glyph_count = cff_index(data, charstrings)?.0.len();
    let sid_name = |sid: usize| -> Option<Vec<u8>> {
        if sid < CFF_STANDARD_STRINGS.len() {
            Some(CFF_STANDARD_STRINGS[sid].to_vec())
        } else {
            strings
                .get(sid - CFF_STANDARD_STRINGS.len())
                .map(|&(a, b)| data[a..b].to_vec())
        }
    };
    // charset: glyph ID -> SID (glyph 0 is always .notdef).
    let mut sids = vec![0usize];
    match offset_of(15)?.unwrap_or(0) {
        // ISOAdobe: glyph i is SID i, for SIDs 1..=228.
        0 => sids.extend((1..glyph_count).map(|g| if g <= 228 { g } else { 0 })),
        1 | 2 => bail!("its CFF program uses a predefined Expert charset"),
        at => {
            let format = byte(at)?;
            let mut p = at + 1;
            while sids.len() < glyph_count {
                match format {
                    0 => {
                        sids.push(card16(p)?);
                        p += 2;
                    }
                    1 | 2 => {
                        let first = card16(p)?;
                        let left = if format == 1 {
                            usize::from(byte(p + 2)?)
                        } else {
                            card16(p + 2)?
                        };
                        p += if format == 1 { 3 } else { 4 };
                        for k in 0..=left {
                            if sids.len() >= glyph_count {
                                break;
                            }
                            sids.push(first + k);
                        }
                    }
                    f => bail!("its CFF program has an unknown charset format {f}"),
                }
            }
        }
    }
    let glyph_name = |gid: usize| sids.get(gid).and_then(|&sid| sid_name(sid));
    let mut names: Vec<Option<Vec<u8>>> = vec![None; 256];
    match offset_of(16)?.unwrap_or(0) {
        0 => {
            for (slot, name) in names.iter_mut().zip(STANDARD_ENCODING.iter()) {
                *slot = name.map(<[u8]>::to_vec);
            }
        }
        1 => bail!("its CFF program uses the predefined Expert encoding"),
        at => {
            let format = byte(at)?;
            let mut p = at + 1;
            match format & 0x7F {
                0 => {
                    let n = usize::from(byte(p)?);
                    p += 1;
                    for gid in 1..=n {
                        names[usize::from(byte(p)?)] = glyph_name(gid);
                        p += 1;
                    }
                }
                1 => {
                    let ranges = byte(p)?;
                    p += 1;
                    let mut gid = 1;
                    for _ in 0..ranges {
                        let first = usize::from(byte(p)?);
                        let left = usize::from(byte(p + 1)?);
                        p += 2;
                        let last = (first + left).min(255);
                        for slot in &mut names[first..=last] {
                            *slot = glyph_name(gid);
                            gid += 1;
                        }
                    }
                }
                f => bail!("its CFF program has an unknown encoding format {f}"),
            }
            // Supplements: extra codes for glyphs already encoded,
            // each naming its glyph's SID directly.
            if format & 0x80 != 0 {
                let count = byte(p)?;
                p += 1;
                for _ in 0..count {
                    let code = usize::from(byte(p)?);
                    names[code] = sid_name(card16(p + 1)?);
                    p += 3;
                }
            }
        }
    }
    for slot in &mut names {
        if slot.as_deref() == Some(b".notdef".as_slice()) {
            *slot = None;
        }
    }
    Ok(Some(names))
}

/// Fills `table` from a program's built-in glyph names. A name that
/// resolves goes in (and into `mapped`); one that doesn't is recorded
/// in `unknown`, and costs a U+FFFD only if a page actually shows
/// it - the same rule as a `/Differences` name.
fn fill_program_table(
    table: &mut [String; 256],
    names: &[Option<Vec<u8>>],
    zapf: bool,
    mapped: &mut HashSet<u8>,
    unknown: &mut BTreeMap<u8, Vec<u8>>,
) {
    for (code, name) in names.iter().enumerate() {
        let (Ok(code), Some(name)) = (u8::try_from(code), name) else {
            continue;
        };
        match difference_glyph_text(name, zapf) {
            Some(text) => {
                table[usize::from(code)] = text;
                mapped.insert(code);
            }
            None => {
                unknown.insert(code, name.clone());
            }
        }
    }
}

/// A font is Symbolic when its `FontDescriptor`'s own `/Flags` bit 3
/// (value 4, PDF 32000-1 Table 123) is set - meaning its glyphs
/// don't correspond to the standard Latin-text character set at all,
/// so no fixed base encoding (StandardEncoding included) can safely
/// stand in for its own, only-the-font-program-knows encoding. A
/// font with no `FontDescriptor` at all (common for an unembedded
/// standard font referenced only by `/BaseFont`) is treated as
/// nonsymbolic unless its own base name is literally `Symbol` or
/// `ZapfDingbats` - the two genuinely symbolic members of the
/// standard 14, both real, fixed, well-known exceptions rather than
/// a guess.
fn font_is_symbolic(
    reader: &mut PdfReader,
    dict: &BTreeMap<Vec<u8>, PdfObj>,
    path: &Path,
) -> Result<bool> {
    let Some(desc) = dict.get(b"FontDescriptor".as_slice()) else {
        return Ok(matches!(
            dict.get(b"BaseFont".as_slice()),
            Some(PdfObj::Name(n)) if n == b"Symbol" || n == b"ZapfDingbats"
        ));
    };
    let PdfObj::Dict(desc) = reader.resolve(desc, 0, path)? else {
        bail!("{path:?} has a /FontDescriptor that is not a dictionary");
    };
    let flags = desc
        .get(b"Flags".as_slice())
        .and_then(PdfObj::as_int)
        .unwrap_or(0);
    Ok(flags & 4 != 0)
}

/// One glyph name from a font's own encoding (a `/Differences` entry,
/// or its embedded program's built-in encoding) to text. Small caps
/// (`r.sc`, `A.sc`) read as the lowercase letter - semantically
/// lowercase, rendered small, which is what a data tool needs (even
/// the strict small-capital codepoints would be less useful here);
/// everything else goes through the shared chain (uni/AGL/TeX/
/// ligature/suffix). In a ZapfDingbats font (`zapf`) the ITC Zapf
/// Dingbats Glyph List answers first, as the AGL specification says.
/// `None` is an unknown glyph.
fn difference_glyph_text(glyph: &[u8], zapf: bool) -> Option<String> {
    if zapf && let Some(text) = generated_glyph_lookup(&ZAPF_DINGBATS_GLYPHS, glyph) {
        return Some(text.to_string());
    }
    if let Some(base) = glyph.strip_suffix(b".sc")
        && base.len() == 1
        && base[0].is_ascii_alphabetic()
    {
        return Some((base[0].to_ascii_lowercase() as char).to_string());
    }
    glyph_to_string(glyph)
}

/// The lowest code the page actually shows whose glyph name couldn't
/// be resolved and that no ToUnicode entry covers - lowest, so the
/// disclosed reason names the same code on every run rather than
/// whichever a `HashSet` happens to yield first.
fn shown_unknown_glyph<'a>(
    required: &HashSet<u8>,
    unknown: &'a BTreeMap<u8, Vec<u8>>,
    cmap: &HashMap<Vec<u8>, String>,
) -> Option<(u8, &'a [u8])> {
    unknown
        .iter()
        .find(|(code, _)| required.contains(code) && !cmap.contains_key([**code].as_slice()))
        .map(|(code, glyph)| (*code, glyph.as_slice()))
}

/// The lowest shown code with no mapping at all (deterministic for
/// the same reason as `shown_unknown_glyph`).
fn first_unmapped_code(required: &HashSet<u8>, mapped: &HashSet<u8>) -> Option<u8> {
    required
        .iter()
        .filter(|c| !mapped.contains(c))
        .min()
        .copied()
}

/// Builds a font's decoding state from its font dictionary.
/// ToUnicode wins when present; otherwise `/Encoding` must resolve
/// to WinAnsi/MacRoman (optionally with `/Differences`), or - when it
/// names no base at all - to the font's implicit base encoding (see
/// `implicit_base_encoding`): an embedded Type 1/CFF program's own
/// built-in encoding, else StandardEncoding for a nonsymbolic font.
/// A symbolic font with no readable program, or a custom base name
/// without ToUnicode, is an error naming the font - the caller reads
/// that font as U+FFFD and discloses why, never a guessed table. A
/// shown code no mapping covers costs one U+FFFD, noted in
/// `text_stats`.
fn build_font(
    reader: &mut PdfReader,
    font_obj: &PdfObj,
    font_desc: &str,
    required: &HashSet<u8>,
    path: &Path,
) -> Result<PdfFont> {
    let font = reader.resolve(font_obj, 0, path)?;
    let PdfObj::Dict(dict) = &font else {
        bail!("{path:?} font {font_desc} is not a dictionary");
    };
    let mut cmap = HashMap::new();
    if let Some(tounicode) = dict.get(b"ToUnicode".as_slice()) {
        let resolved = reader.resolve(tounicode, 0, path)?;
        let PdfObj::Stream { data, .. } = &resolved else {
            bail!("{path:?} font {font_desc} has a non-stream /ToUnicode");
        };
        cmap = parse_tounicode(data, font_desc, path)?;
    }
    let composite = matches!(
        dict.get(b"Subtype".as_slice()),
        Some(PdfObj::Name(s)) if s == b"Type0"
    );
    let zapf = base_font_name(dict) == Some(b"ZapfDingbats".as_slice());
    let identity_name = match (composite, dict.get(b"Encoding".as_slice())) {
        (true, Some(enc)) => match reader.resolve(enc, 0, path)? {
            PdfObj::Name(n) if n == b"Identity-H" || n == b"Identity-V" => Some(n),
            _ => None,
        },
        _ => None,
    };
    let identity = identity_name.is_some();
    // Base table: WinAnsi unless the font says MacRoman. Unknown
    // base names are fine *with* a CMap (it only backs unmapped
    // codes) but fatal without one.
    let mut table = std::array::from_fn(|_| "\u{FFFD}".to_string());
    if let Some(enc) = dict.get(b"Encoding".as_slice()) {
        let resolved = reader.resolve(enc, 0, path)?;
        match &resolved {
            PdfObj::Name(n) if n == b"WinAnsiEncoding" => {
                fill_base_table(&mut table, false);
            }
            PdfObj::Name(n) if n == b"MacRomanEncoding" => {
                fill_base_table(&mut table, true);
            }
            PdfObj::Name(n) => {
                if cmap.is_empty() {
                    // A ToUnicode can be present but map nothing (just
                    // a codespace range - a real Word/SymbolMT shape);
                    // saying "without /ToUnicode" there would send
                    // someone looking for a missing entry.
                    let what = if dict.contains_key(b"ToUnicode".as_slice()) {
                        "with a /ToUnicode that maps no codes"
                    } else {
                        "without /ToUnicode"
                    };
                    bail!(
                        "{path:?} font {font_desc} uses /{} {what} - re-save with WinAnsi/MacRoman or an embedded ToUnicode CMap",
                        String::from_utf8_lossy(n)
                    );
                }
                fill_base_table(&mut table, false);
            }
            PdfObj::Dict(d) => {
                // With no /BaseEncoding, the differences apply to the
                // font's implicit base (ISO 32000-1 Table 114). When
                // that base can't be determined - a symbolic font
                // whose program can't be read - only Differences-
                // mapped codes are decodable: rather than assume a
                // base (silently mistranslating unlisted codes), the
                // page's actually-shown codes are checked below, and
                // one outside the mapped range reads as U+FFFD with
                // the exact code in the disclosed reason. A program's
                // own encoding gets the same shown-codes check, since
                // it can leave codes unassigned too.
                let mut needs_coverage_check = false;
                let mut mapped: HashSet<u8> = HashSet::new();
                // Glyph names this reader can't resolve, by code. A
                // font's /Differences (or its program's encoding)
                // routinely names glyphs a given page never shows
                // (or that its ToUnicode already covers), so an
                // unknown name only matters once a page shows it -
                // see `shown_unknown_glyph`.
                let mut unknown: BTreeMap<u8, Vec<u8>> = BTreeMap::new();
                if let Some(base) = d.get(b"BaseEncoding".as_slice()) {
                    let base_resolved = reader.resolve(base, 0, path)?;
                    match &base_resolved {
                        PdfObj::Name(n) if n == b"WinAnsiEncoding" => {
                            fill_base_table(&mut table, false);
                        }
                        PdfObj::Name(n) if n == b"MacRomanEncoding" => {
                            fill_base_table(&mut table, true);
                        }
                        PdfObj::Name(n) => {
                            if cmap.is_empty() {
                                bail!(
                                    "{path:?} font {font_desc} uses /{} without /ToUnicode - re-save with WinAnsi/MacRoman or an embedded ToUnicode CMap",
                                    String::from_utf8_lossy(n)
                                );
                            }
                            fill_base_table(&mut table, false);
                        }
                        _ => bail!("{path:?} font {font_desc} has a malformed /BaseEncoding"),
                    }
                } else if cmap.is_empty() {
                    match implicit_base_encoding(reader, dict, path)? {
                        ImplicitBase::Program(names, _) => {
                            fill_program_table(&mut table, &names, zapf, &mut mapped, &mut unknown);
                            needs_coverage_check = true;
                        }
                        ImplicitBase::Standard => fill_standard_table(&mut table),
                        ImplicitBase::Unknown(_) => needs_coverage_check = true,
                    }
                } else {
                    fill_base_table(&mut table, false);
                }
                if let Some(diffs) = d.get(b"Differences".as_slice()) {
                    let diff_resolved = reader.resolve(diffs, 0, path)?;
                    let PdfObj::Array(items) = &diff_resolved else {
                        bail!("{path:?} font {font_desc} has a malformed /Differences");
                    };
                    let mut code: i64 = -1;
                    for item in items {
                        match item {
                            PdfObj::Int(n) => {
                                if *n < 0 || *n > 255 {
                                    bail!(
                                        "{path:?} font {font_desc} has a /Differences code out of range: {n}"
                                    );
                                }
                                code = *n;
                            }
                            PdfObj::Name(glyph) => {
                                if code < 0 {
                                    bail!(
                                        "{path:?} font {font_desc} has a /Differences name before any code"
                                    );
                                }
                                // Each name advances the code by one, so
                                // `[255 /a /b]` runs past the last
                                // single-byte code - the same malformed
                                // shape as an explicit out-of-range code.
                                let Ok(slot) = u8::try_from(code) else {
                                    bail!(
                                        "{path:?} font {font_desc} has a /Differences entry past code 255"
                                    );
                                };
                                match difference_glyph_text(glyph, zapf) {
                                    Some(text) => {
                                        table[slot as usize] = text;
                                        mapped.insert(slot);
                                        unknown.remove(&slot);
                                    }
                                    None => {
                                        table[slot as usize] = "\u{FFFD}".to_string();
                                        mapped.remove(&slot);
                                        unknown.insert(slot, glyph.clone());
                                    }
                                }
                                code += 1;
                            }
                            _ => bail!(
                                "{path:?} font {font_desc} has a malformed /Differences entry"
                            ),
                        }
                    }
                }
                // A shown code with no mapping reads as U+FFFD (its
                // table slot); only the reason is recorded here, for
                // `columns_from_pdf` to disclose.
                if let Some((code, glyph)) = shown_unknown_glyph(required, &unknown, &cmap) {
                    reader.text_stats.note_code_gap(|| {
                        format!(
                            "font {font_desc} maps code {code} to unknown glyph /{}",
                            String::from_utf8_lossy(glyph)
                        )
                    });
                }
                if needs_coverage_check
                    && let Some(missing) = first_unmapped_code(required, &mapped)
                {
                    reader.text_stats.note_code_gap(|| {
                            format!(
                                "font {font_desc} shows code {missing} with no mapping (no base encoding, no ToUnicode)"
                            )
                        });
                }
            }
            _ => bail!("{path:?} font {font_desc} has a malformed /Encoding"),
        }
    } else if cmap.is_empty() {
        // No `/Encoding` entry at all, no `/ToUnicode`: the font's
        // own built-in encoding applies (PDF 32000-1 9.6.6.2) - read
        // straight from an embedded Type 1/CFF program when there is
        // one, since that's the only authority for a symbolic font
        // (a real LaTeX/dvips Type 1 program states its vector in its
        // own cleartext), the published encoding of an unembedded
        // Symbol/ZapfDingbats standard font, else StandardEncoding for
        // a nonsymbolic font (see `STANDARD_ENCODING`'s own doc
        // comment). Any other symbolic font with no readable program
        // reads as U+FFFD, disclosed, not a guess.
        match implicit_base_encoding(reader, dict, path)? {
            ImplicitBase::Program(names, source) => {
                let mut mapped = HashSet::new();
                let mut unknown = BTreeMap::new();
                fill_program_table(&mut table, &names, zapf, &mut mapped, &mut unknown);
                if let Some((code, glyph)) = shown_unknown_glyph(required, &unknown, &cmap) {
                    reader.text_stats.note_code_gap(|| {
                        format!(
                            "font {font_desc} maps code {code} to unknown glyph /{} (in {source})",
                            String::from_utf8_lossy(glyph)
                        )
                    });
                }
                if let Some(missing) = first_unmapped_code(required, &mapped) {
                    reader.text_stats.note_code_gap(|| {
                        format!(
                            "font {font_desc} shows code {missing}, which {source} doesn't assign"
                        )
                    });
                }
            }
            ImplicitBase::Standard => fill_standard_table(&mut table),
            ImplicitBase::Unknown(why) => bail!(
                "{path:?} font {font_desc} has no usable encoding (no /Encoding, no /ToUnicode){why}"
            ),
        }
    } else {
        fill_base_table(&mut table, false);
    }
    let width = if identity {
        CodeWidth::Two
    } else if composite {
        CodeWidth::Variable
    } else {
        CodeWidth::One
    };
    let advances = font_advances(reader, dict, &table, path);
    let vertical = (identity_name.as_deref() == Some(b"Identity-V".as_slice()))
        .then(|| vertical_advance(reader, dict, path));
    Ok(PdfFont {
        cmap,
        table,
        width,
        advances,
        vertical,
    })
}

/// UTF-16BE bytes to `String` (ToUnicode destinations). Surrogate
/// pairs combine; lone surrogates and a dangling odd byte become
/// U+FFFD rather than failing the whole CMap over one bad entry.
/// Iterates plain `.chunks(2)` (not `chunks_exact`, which a newer
/// clippy flags for constant sizes elsewhere in this file) and matches
/// on each chunk's real length, so the odd-tail case needs no
/// separate remainder check.
fn utf16be_to_string(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut chunks = bytes.chunks(2);
    while let Some(chunk) = chunks.next() {
        let unit = match chunk {
            [hi, lo] => u16::from_be_bytes([*hi, *lo]),
            [_] => {
                out.push('\u{FFFD}');
                continue;
            }
            _ => continue,
        };
        if (0xD800..0xDC00).contains(&unit) {
            match chunks.next() {
                Some([hi, lo]) => {
                    let low = u16::from_be_bytes([*hi, *lo]);
                    if (0xDC00..0xE000).contains(&low) {
                        let c =
                            0x10000 + (u32::from(unit - 0xD800) << 10) + u32::from(low - 0xDC00);
                        out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                    } else {
                        out.push('\u{FFFD}');
                    }
                }
                _ => out.push('\u{FFFD}'),
            }
        } else if (0xDC00..0xE000).contains(&unit) {
            out.push('\u{FFFD}');
        } else {
            out.push(char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}'));
        }
    }
    out
}

/// Parses a `/ToUnicode` CMap stream into source-bytes to Unicode
/// text. Only `bfchar`/`bfrange` carry mappings - `codespacerange`,
/// `notdef` ranges, and the PostScript prologue (`/CIDInit ... def`,
/// `begincmap` boilerplate) are skipped by matching their own
/// begin/end markers, never parsed for meaning. Entry counts after
/// `beginbfchar` are not trusted (real CMaps miscount); entries are
/// read until the matching end marker instead. Range expansion is
/// capped: a single range over 65536 entries or a map over 200000
/// total is a clean error, since a 3-byte full range would otherwise
/// mean 16M HashMap entries from a few input bytes.
fn parse_tounicode(data: &[u8], font_desc: &str, path: &Path) -> Result<HashMap<Vec<u8>, String>> {
    fn be_int(bytes: &[u8]) -> u32 {
        bytes.iter().fold(0u32, |a, &b| (a << 8) | u32::from(b))
    }
    fn int_be(mut value: u32, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for slot in out.iter_mut().rev() {
            *slot = (value & 0xFF) as u8;
            value >>= 8;
        }
        out
    }
    let mut map = HashMap::new();
    let mut lex = PdfLexer::new(data);
    loop {
        lex.skip_ws();
        if lex.exhausted() {
            break;
        }
        let rest = &lex.data[lex.pos..];
        if rest.starts_with(b"beginbfchar") {
            lex.pos += 11;
            loop {
                lex.skip_ws();
                if lex.data[lex.pos..].starts_with(b"endbfchar") {
                    lex.pos += 9;
                    break;
                }
                if lex.exhausted() {
                    bail!("{path:?} font {font_desc} has an unterminated bfchar block");
                }
                let src = lex.parse_object(0)?;
                let dst = lex.parse_object(0)?;
                let (PdfObj::Str(s), PdfObj::Str(d)) = (src, dst) else {
                    bail!("{path:?} font {font_desc} has a malformed bfchar entry");
                };
                map.insert(s, utf16be_to_string(&d));
                if map.len() > 200_000 {
                    bail!("{path:?} font {font_desc} has a suspiciously large ToUnicode map");
                }
            }
        } else if rest.starts_with(b"beginbfrange") {
            lex.pos += 12;
            loop {
                lex.skip_ws();
                if lex.data[lex.pos..].starts_with(b"endbfrange") {
                    lex.pos += 10;
                    break;
                }
                if lex.exhausted() {
                    bail!("{path:?} font {font_desc} has an unterminated bfrange block");
                }
                let lo = lex.parse_object(0)?;
                let hi = lex.parse_object(0)?;
                let dst = lex.parse_object(0)?;
                let (PdfObj::Str(lo_b), PdfObj::Str(hi_b)) = (lo, hi) else {
                    bail!("{path:?} font {font_desc} has a malformed bfrange range");
                };
                if lo_b.len() != hi_b.len() || lo_b.is_empty() || lo_b.len() > 4 {
                    bail!("{path:?} font {font_desc} has a malformed bfrange range");
                }
                let (lo_n, hi_n) = (be_int(&lo_b), be_int(&hi_b));
                if hi_n < lo_n || hi_n - lo_n > 65536 {
                    bail!("{path:?} font {font_desc} has a bfrange too large to expand");
                }
                match dst {
                    PdfObj::Str(d) => {
                        let width = d.len();
                        let base = be_int(&d);
                        for step in 0..=(hi_n - lo_n) {
                            map.insert(
                                int_be(lo_n + step, lo_b.len()),
                                utf16be_to_string(&int_be(base + step, width)),
                            );
                        }
                    }
                    PdfObj::Array(items) => {
                        if items.len() as u32 != hi_n - lo_n + 1 {
                            bail!(
                                "{path:?} font {font_desc} has a bfrange array of the wrong length"
                            );
                        }
                        for (step, item) in items.iter().enumerate() {
                            let PdfObj::Str(d) = item else {
                                bail!(
                                    "{path:?} font {font_desc} has a malformed bfrange array entry"
                                );
                            };
                            map.insert(
                                int_be(lo_n + step as u32, lo_b.len()),
                                utf16be_to_string(d),
                            );
                        }
                    }
                    _ => bail!("{path:?} font {font_desc} has a malformed bfrange destination"),
                }
                if map.len() > 200_000 {
                    bail!("{path:?} font {font_desc} has a suspiciously large ToUnicode map");
                }
            }
        } else if rest.starts_with(b"begin") {
            // `begincmap`, `begincodespacerange`, `beginnotdefrange`,
            // ... - skip to the matching end marker rather than
            // parsing PostScript boilerplate for meaning. A *bare*
            // `begin` is different: a dict-stack operator from the
            // prologue (`/CIDInit /ProcSet findresource begin`), not
            // a block - consuming just the word. Getting this wrong
            // eats the first real block: the end-search for a bare
            // `begin` lands on the `end` inside `endbfchar`, swallowing
            // every mapping with it (caught by the bfchar unit test,
            // whose prologue has exactly this shape).
            let mut e = lex.pos + 5;
            while lex.data.get(e).is_some_and(|b| b.is_ascii_alphanumeric()) {
                e += 1;
            }
            if e == lex.pos + 5 {
                lex.pos = e;
                continue;
            }
            // `begincmap` is only a wrapper: the bfchar/bfrange blocks
            // that carry the real mappings live *inside* it, so it is
            // consumed, not skipped (an earlier draft skipped to
            // `endcmap` and every ToUnicode font came out empty -
            // caught by the first real two-font file, whose CMap font
            // then failed as "no usable encoding").
            if &lex.data[lex.pos + 5..e] == b"cmap" {
                lex.pos = e;
                continue;
            }
            let suffix = lex.data[lex.pos + 5..e].to_vec();
            let mut end = Vec::with_capacity(3 + suffix.len());
            end.extend_from_slice(b"end");
            end.extend_from_slice(&suffix);
            match lex.data[e..]
                .windows(end.len())
                .position(|w| w == end.as_slice())
            {
                Some(off) => lex.pos = e + off + end.len(),
                None => bail!("{path:?} font {font_desc} has an unterminated CMap block"),
            }
        } else if rest.starts_with(b"end") {
            let mut e = lex.pos + 3;
            while lex.data.get(e).is_some_and(|b| b.is_ascii_alphanumeric()) {
                e += 1;
            }
            lex.pos = e;
        } else if rest.first().is_some_and(|b| b.is_ascii_alphabetic()) {
            // PostScript prologue operators (`def`, `dup`, `put`,
            // `findresource`, ...) - consumed and discarded.
            let mut e = lex.pos;
            while lex.data.get(e).is_some_and(|b| b.is_ascii_alphanumeric()) {
                e += 1;
            }
            lex.pos = e;
        } else {
            // Numbers, names, hex strings, arrays - parsed and
            // discarded (counts, `CMapName`, ...).
            lex.parse_object(0).map(|_| ())?;
        }
    }
    Ok(map)
}

/// One page plus its effective (inherited) resources - the pair
/// `page_list` walks and `page_text` consumes.
type ResolvedPage = (BTreeMap<Vec<u8>, PdfObj>, BTreeMap<Vec<u8>, PdfObj>);

impl PdfReader {
    /// Walks the page tree from the catalog, returning each page's own
    /// dictionary alongside its effective `/Resources` (inherited down
    /// through every `/Pages` ancestor that provides one - the spec's
    /// own inheritable-attributes rule, of which only Resources
    /// matters for text). Document order is preserved (kids pushed
    /// reversed onto an explicit stack, no recursion). A node with no
    /// `/Type` but with `/Kids` (or `/Contents`) is treated as
    /// Pages (or Page) on that structural evidence alone - real
    /// writers sometimes omit the marker. Anything else is a clean
    /// error, never a skipped subtree that would silently lose pages.
    fn page_list(&mut self, path: &Path) -> Result<Vec<ResolvedPage>> {
        let root_ref = self
            .trailer
            .get(b"Root".as_slice())
            .cloned()
            .unwrap_or(PdfObj::Null);
        let root = self.resolve(&root_ref, 0, path)?;
        let PdfObj::Dict(root_d) = &root else {
            bail!("{path:?} has no document catalog (/Root)");
        };
        let pages_ref = root_d
            .get(b"Pages".as_slice())
            .cloned()
            .unwrap_or(PdfObj::Null);
        let pages = self.resolve(&pages_ref, 0, path)?;
        let mut out = Vec::new();
        let mut stack = vec![(pages, BTreeMap::new(), 0usize)];
        while let Some((node, resources, depth)) = stack.pop() {
            if depth > MAX_PDF_DEPTH {
                bail!("{path:?} has a page tree nested too deep");
            }
            let node = self.resolve(&node, 0, path)?;
            let PdfObj::Dict(d) = &node else {
                bail!("{path:?} has a page tree node that is not a dictionary");
            };
            let kind = d.get(b"Type".as_slice()).and_then(PdfObj::as_name);
            let resources = match d.get(b"Resources".as_slice()) {
                Some(r) => match self.resolve(r, 0, path)? {
                    PdfObj::Dict(m) => m,
                    PdfObj::Null => resources,
                    _ => bail!("{path:?} has a page with /Resources that is not a dictionary"),
                },
                None => resources,
            };
            let is_pages = kind == Some(b"Pages".as_slice())
                || (kind.is_none() && d.contains_key(b"Kids".as_slice()));
            let is_page = kind == Some(b"Page".as_slice())
                || (kind.is_none() && d.contains_key(b"Contents".as_slice()));
            if is_pages {
                let kids_ref = d.get(b"Kids".as_slice()).cloned().unwrap_or(PdfObj::Null);
                let kids = self.resolve(&kids_ref, 0, path)?;
                let PdfObj::Array(kids) = kids else {
                    bail!("{path:?} has a /Pages node whose /Kids is not an array");
                };
                for kid in kids.iter().rev() {
                    stack.push((kid.clone(), resources.clone(), depth + 1));
                }
            } else if is_page {
                out.push((d.clone(), resources));
            } else {
                bail!("{path:?} has a page tree node that is neither /Pages nor /Page");
            }
        }
        Ok(out)
    }

    /// Extracts one page's text: every `/Contents` stream (single or
    /// array, concatenated with a newline so no operator can glue
    /// across the boundary) walked for text-showing operators, each
    /// span decoded through its `/Tf`-selected font and placed by
    /// where it's drawn (see `TextLayout`). A page with no `/Contents`
    /// is blank, not broken - empty text, still a record. The real
    /// work is `render_content_text`, called here with the page's own
    /// top-level resources, a fresh `FontScope::Page`, and the default
    /// (identity) transformation matrix.
    fn page_text(
        &mut self,
        page: &BTreeMap<Vec<u8>, PdfObj>,
        resources: &BTreeMap<Vec<u8>, PdfObj>,
        page_idx: usize,
        font_cache: &mut HashMap<(FontScope, Vec<u8>), PdfFont>,
        path: &Path,
    ) -> Result<String> {
        let page_no = page_idx + 1;
        let contents = match page.get(b"Contents".as_slice()) {
            None => return Ok(String::new()),
            Some(c) => self.resolve(c, 0, path)?,
        };
        let mut datas: Vec<Vec<u8>> = Vec::new();
        match contents {
            PdfObj::Stream { data, .. } => datas.push(data),
            PdfObj::Array(items) => {
                for item in items {
                    match self.resolve(&item, 0, path)? {
                        PdfObj::Stream { data, .. } => datas.push(data),
                        _ => bail!("{path:?} page {page_no} has a non-stream /Contents entry"),
                    }
                }
            }
            PdfObj::Null => return Ok(String::new()),
            _ => bail!("{path:?} page {page_no} has a malformed /Contents"),
        }
        let mut data = Vec::new();
        for (i, d) in datas.iter().enumerate() {
            if i > 0 {
                data.push(b'\n');
            }
            data.extend_from_slice(d);
        }
        let mut xobject_counter = 0u32;
        let mut layout = TextLayout::default();
        self.render_content_text(
            &data,
            resources,
            FontScope::Page(page_idx),
            IDENTITY,
            page_no,
            font_cache,
            &mut xobject_counter,
            &mut layout,
            0,
            path,
        )?;
        Ok(layout.finish().trim().to_string())
    }

    /// Walks one already-decoded content stream's text-showing
    /// operators (a page's own `/Contents`, or - recursively - a
    /// Form XObject's own nested content, `/Name Do` naming one
    /// against `/Resources /XObject`) and lays the real text out in
    /// `layout`. A Form (as opposed to an Image) XObject is exactly
    /// another content stream with its own operators and its own
    /// optional `/Resources` (falling back to the invoking scope's own
    /// resources when absent, per spec) - the same "run of graphics
    /// operators with text-showing calls mixed in" shape a page's own
    /// top-level content already is, so recursing straight back into
    /// this same function handles it, with the Form's `/Matrix`
    /// concatenated onto the current transformation matrix `ctm`.
    /// `depth` guards against a cyclic or adversarially deep XObject
    /// chain (`MAX_XOBJECT_DEPTH`); `xobject_counter` hands every Form
    /// invocation its own fresh `FontScope`, so a font name that means
    /// something different inside the Form than it does in the
    /// invoking scope can never be conflated with it (see
    /// `FontScope`'s own doc comment).
    ///
    /// Each string is placed where ISO 32000-1 9.4.4 draws it: the text
    /// rendering matrix `[size*h_scale 0 0 size 0 rise] x Tm x CTM`
    /// gives its start and direction, and its glyphs' advances (see
    /// `PdfFont::advance`) move the text matrix to where the next one
    /// starts.
    #[allow(clippy::too_many_arguments)]
    fn render_content_text(
        &mut self,
        data: &[u8],
        resources: &BTreeMap<Vec<u8>, PdfObj>,
        scope: FontScope,
        ctm: Matrix,
        page_no: usize,
        font_cache: &mut HashMap<(FontScope, Vec<u8>), PdfFont>,
        xobject_counter: &mut u32,
        layout: &mut TextLayout,
        depth: usize,
        path: &Path,
    ) -> Result<()> {
        if depth > MAX_XOBJECT_DEPTH {
            bail!(
                "{path:?} page {page_no} has Form XObjects nested too deep - \
                     refusing rather than recursing without bound"
            );
        }
        let spans = content_spans(data)
            .with_context(|| format!("failed reading page {page_no} of {path:?}"))?;
        let fonts: BTreeMap<Vec<u8>, PdfObj> = match resources.get(b"Font".as_slice()) {
            None => BTreeMap::new(),
            Some(f) => match self.resolve(f, 0, path)? {
                PdfObj::Dict(m) => m,
                PdfObj::Null => BTreeMap::new(),
                _ => bail!("{path:?} page {page_no} has /Font resources that are not a dictionary"),
            },
        };
        // Codes each font actually shows on this page: a Differences-
        // only font (no base, no CMap) is accepted exactly when every
        // shown code has an explicit mapping - computed up front from
        // the raw spans, before any font builds.
        let mut required: HashMap<Vec<u8>, HashSet<u8>> = HashMap::new();
        for span in &spans {
            if let CSpan::Show { font, bytes, .. } = span {
                required
                    .entry(font.clone())
                    .or_default()
                    .extend(bytes.iter().copied());
            }
        }
        let no_codes: HashSet<u8> = HashSet::new();
        let mut ctm = ctm;
        let mut saved_ctm: Vec<Matrix> = Vec::new();
        let mut tm = IDENTITY;
        let mut tlm = IDENTITY;
        // Open marked-content sequences, innermost last: whether each
        // started a replacement. Only the outermost ActualText counts -
        // it stands in for everything inside it, nested ActualText
        // included. Past `MAX_GSTATE_DEPTH`, levels are only counted,
        // so every `EMC` still closes the sequence it belongs to.
        let mut marked: Vec<bool> = Vec::new();
        let mut marked_overflow = 0usize;
        // ActualText of the named property lists seen so far: a file can
        // open thousands of sequences on one name (`/OC /MC0 BDC`).
        let mut named_text: HashMap<Vec<u8>, Option<String>> = HashMap::new();
        for span in spans {
            match span {
                CSpan::BeginMarked(props) => {
                    if marked.len() >= MAX_GSTATE_DEPTH {
                        marked_overflow += 1;
                        continue;
                    }
                    let text = match props {
                        _ if layout.replacing() => None,
                        Some(PdfObj::Dict(d)) => self.actual_text(&d, path),
                        Some(PdfObj::Name(n)) => match named_text.get(&n) {
                            Some(text) => text.clone(),
                            None => {
                                let text = self.named_actual_text(&n, resources, path);
                                named_text.insert(n, text.clone());
                                text
                            }
                        },
                        _ => None,
                    };
                    marked.push(text.is_some());
                    if let Some(text) = text {
                        layout.begin_replacement(text);
                    }
                }
                CSpan::EndMarked => {
                    if marked_overflow > 0 {
                        marked_overflow -= 1;
                    } else if marked.pop() == Some(true) {
                        layout.end_replacement();
                    }
                }
                CSpan::BeginText => {
                    tm = IDENTITY;
                    tlm = IDENTITY;
                }
                CSpan::SetMatrix(m) => {
                    tm = m;
                    tlm = m;
                }
                CSpan::MoveLine(tx, ty) => {
                    tlm = mat_mul(&translate(tx, ty), &tlm);
                    tm = tlm;
                }
                CSpan::Adjust(dx) => tm = mat_mul(&translate(dx, 0.0), &tm),
                CSpan::Concat(m) => ctm = mat_mul(&m, &ctm),
                CSpan::Save => {
                    if saved_ctm.len() < MAX_GSTATE_DEPTH {
                        saved_ctm.push(ctm);
                    }
                }
                CSpan::Restore => {
                    if let Some(m) = saved_ctm.pop() {
                        ctm = m;
                    }
                }
                CSpan::Show { font, bytes, state } => {
                    if font.is_empty() {
                        bail!("{path:?} page {page_no} shows text before any font is selected");
                    }
                    let key = (scope, font.clone());
                    if !font_cache.contains_key(&key) {
                        let desc = format!("/{}/page{page_no}", String::from_utf8_lossy(&font));
                        let req = required.get(&font).unwrap_or(&no_codes);
                        let fdict = fonts.get(&font);
                        let built = match fdict {
                            Some(fdict) => build_font(self, fdict, &desc, req, path),
                            None => Err(anyhow!(
                                "{path:?} page {page_no} uses undefined font /{}",
                                String::from_utf8_lossy(&font)
                            )),
                        };
                        // A font that can't be built costs only its own
                        // text: it reads as U+FFFD, and the failure is
                        // counted (once per font object) and disclosed on
                        // the `text` column - never a silent gap, and no
                        // longer the whole document's refusal.
                        let built = match built {
                            Ok(built) => built,
                            Err(e) => {
                                let id = match fdict {
                                    Some(PdfObj::Ref(n, _)) => format!("obj {n}"),
                                    _ => desc.clone(),
                                };
                                self.text_stats.undecodable_fonts.insert(id);
                                if self.text_stats.first_font_failure.is_none() {
                                    self.text_stats.first_font_failure =
                                        Some(without_path_prefix(&e.to_string(), path));
                                }
                                undecodable_font(self, fdict, path)
                            }
                        };
                        font_cache.insert(key.clone(), built);
                    }
                    let Some(pdf_font) = font_cache.get(&key) else {
                        continue;
                    };
                    if bytes.is_empty() {
                        continue;
                    }
                    let m = mat_mul(&tm, &ctm);
                    let trm = mat_mul(
                        &[
                            state.size * state.h_scale,
                            0.0,
                            0.0,
                            state.size,
                            0.0,
                            state.rise,
                        ],
                        &m,
                    );
                    let em = trm[2].hypot(trm[3]);
                    // Text advances along text space x, or - written
                    // vertically - down text space y.
                    let (ax, ay) = if pdf_font.vertical.is_some() {
                        (-m[2], -m[3])
                    } else {
                        (m[0], m[1])
                    };
                    let len = ax.hypot(ay);
                    let dir = if len > 1e-12 {
                        (ax / len, ay / len)
                    } else {
                        (1.0, 0.0)
                    };
                    // Moving the text matrix `p` along the line moves the
                    // glyph origin `p * (ax, ay)` in device space.
                    let origin = (trm[4], trm[5]);
                    let at = |p: f64| (origin.0 + p * ax, origin.1 + p * ay);
                    // Codes ActualText stands in for aren't lost, however
                    // their font decodes them.
                    let replaced = layout.replacing();
                    layout.begin_string();
                    let (advance, unmapped) =
                        pdf_font.layout_glyphs(&bytes, &state, |text, pen, ink| {
                            let start = at(pen);
                            let end = at(pen + ink);
                            let cjk = text.chars().any(is_cjk);
                            layout.push(
                                text,
                                start,
                                LastGlyph {
                                    start,
                                    end,
                                    dir,
                                    em,
                                    cjk,
                                },
                            );
                        });
                    if !replaced {
                        self.text_stats.unmapped_codes += unmapped;
                    }
                    tm = if pdf_font.vertical.is_some() {
                        mat_mul(&translate(0.0, -advance), &tm)
                    } else {
                        mat_mul(&translate(advance, 0.0), &tm)
                    };
                }
                CSpan::XObjectRef(name) => {
                    // Resolving *any* stream object - Form or Image -
                    // eagerly runs its own `/Filter` chain (there's no
                    // "peek at the dict only" mode - see `load_stream`),
                    // and the overwhelming majority of `/Do` targets in
                    // a real file are Images using a codec this reader
                    // was only ever built to decode inside an actual
                    // page content stream, not speculatively here (a
                    // JPEG/DCT photo, an LZW-compressed scan, ...). One
                    // bad or simply-not-a-Form XObject must never cost
                    // the rest of the page's real, unrelated text - the
                    // same per-unit isolation this project's own
                    // Parquet/`.npz` readers already apply - so every
                    // failure from resolving one is swallowed here,
                    // not propagated with `?`.
                    let Some(xobjects_ref) = resources.get(b"XObject".as_slice()) else {
                        continue;
                    };
                    let Ok(PdfObj::Dict(xobjects)) = self.resolve(xobjects_ref, 0, path) else {
                        continue;
                    };
                    let Some(entry) = xobjects.get(&name) else {
                        continue;
                    };
                    let Ok(PdfObj::Stream {
                        dict: xdict,
                        data: xdata,
                    }) = self.resolve(entry, 0, path)
                    else {
                        continue;
                    };
                    let is_form = matches!(
                        xdict.get(b"Subtype".as_slice()),
                        Some(PdfObj::Name(n)) if n == b"Form"
                    );
                    if !is_form {
                        continue;
                    }
                    let xres = match xdict.get(b"Resources".as_slice()) {
                        Some(r) => match self.resolve(r, 0, path) {
                            Ok(PdfObj::Dict(m)) => m,
                            _ => resources.clone(),
                        },
                        None => resources.clone(),
                    };
                    // A Form's `/Matrix` maps its space into the user
                    // space it's drawn in (ISO 32000-1 8.10.1).
                    let matrix = match xdict.get(b"Matrix".as_slice()) {
                        Some(m) => match self.resolve(m, 0, path) {
                            Ok(PdfObj::Array(items)) => matrix_from(&items),
                            _ => None,
                        },
                        None => None,
                    }
                    .unwrap_or(IDENTITY);
                    *xobject_counter += 1;
                    let xscope = FontScope::XObject {
                        page: page_no,
                        invocation: *xobject_counter,
                    };
                    // A Form's own content genuinely failing to parse
                    // (a malformed operand, text before any font) is the
                    // same "not worth losing the rest of the page over"
                    // case as the resolve failures above, not a reason
                    // to fail the whole page - but unlike an Image, a
                    // Form is known to carry text, so skipping it is
                    // recorded and disclosed on the `text` column (see
                    // `PdfTextStats`), never silent. The failed Form's
                    // own partial text and counts are rolled back so
                    // only the skip itself counts.
                    let before = (
                        self.text_stats.unmapped_codes,
                        self.text_stats.skipped_forms,
                        layout.mark(),
                    );
                    if let Err(e) = self.render_content_text(
                        &xdata,
                        &xres,
                        xscope,
                        mat_mul(&matrix, &ctm),
                        page_no,
                        font_cache,
                        xobject_counter,
                        layout,
                        depth + 1,
                        path,
                    ) {
                        let (codes, skipped, mark) = before;
                        self.text_stats.unmapped_codes = codes;
                        self.text_stats.skipped_forms = skipped + 1;
                        layout.roll_back(mark);
                        if self.text_stats.first_skip_reason.is_none() {
                            self.text_stats.first_skip_reason = Some(format!(
                                "Form /{} on page {page_no}: {}",
                                String::from_utf8_lossy(&name),
                                without_path_prefix(root_cause(&e), path)
                            ));
                        }
                    }
                }
            }
        }
        // A sequence still open when its stream ends closes there: a
        // Form's unbalanced `BDC` must not swallow the page text after
        // its `Do`.
        if marked.contains(&true) {
            layout.end_replacement();
        }
        Ok(())
    }

    /// The `/ActualText` of a marked-content property list (ISO 32000-1
    /// 14.9.4), ready for layout (`actual_text_from_bytes`); `None`
    /// without a usable one. Nothing here fails the page - a property
    /// list that doesn't resolve just has no replacement text.
    fn actual_text(&mut self, props: &BTreeMap<Vec<u8>, PdfObj>, path: &Path) -> Option<String> {
        let value = props.get(b"ActualText".as_slice())?;
        let Ok(PdfObj::Str(bytes)) = self.resolve(value, 0, path) else {
            return None;
        };
        actual_text_from_bytes(&bytes)
    }

    /// `actual_text` for a property list named in `/Resources
    /// /Properties`. An encrypted file's are skipped: their strings are
    /// still encrypted (this reader decrypts streams, not the strings in
    /// other objects), unlike inline ActualText, which arrives with its
    /// content stream already decrypted.
    fn named_actual_text(
        &mut self,
        name: &[u8],
        resources: &BTreeMap<Vec<u8>, PdfObj>,
        path: &Path,
    ) -> Option<String> {
        if self.encryption.is_some() {
            return None;
        }
        let all = resources.get(b"Properties".as_slice())?;
        let Ok(PdfObj::Dict(all)) = self.resolve(all, 0, path) else {
            return None;
        };
        let Ok(PdfObj::Dict(props)) = self.resolve(all.get(name)?, 0, path) else {
            return None;
        };
        self.actual_text(&props, path)
    }
}

#[cfg(test)]
mod font_tests {
    use super::*;

    #[test]
    fn glyph_chain_resolves_ligatures_and_suffixes() {
        // Mechanical `X_y` ligatures read as their letters; subset
        // tags retry the basename; `f_i` still takes the AGL
        // ligature, not the split.
        assert_eq!(glyph_to_string(b"T_h").as_deref(), Some("Th"));
        assert_eq!(glyph_to_string(b"f_i").as_deref(), Some("ﬁ"));
        assert_eq!(glyph_to_string(b"Euro.069").as_deref(), Some("€"));
        assert_eq!(glyph_to_string(b"uni2010"), Some("\u{2010}".to_string()));
        assert_eq!(glyph_to_string(b"g0"), None);
    }

    #[test]
    fn agl_covers_ascii_punct_greek_and_math_waves() {
        assert_eq!(agl_lookup(b"comma"), Some(','));
        assert_eq!(agl_lookup(b"period"), Some('.'));
        assert_eq!(agl_lookup(b"at"), Some('@'));
        assert_eq!(agl_lookup(b"zero"), Some('0'));
        assert_eq!(agl_lookup(b"f_i"), Some('\u{FB01}'));
        assert_eq!(agl_lookup(b".notdef"), Some('\u{FFFD}'));
        assert_eq!(agl_lookup(b"periodcentered"), Some('\u{00B7}'));
        assert_eq!(agl_lookup(b"summation"), Some('\u{2211}'));
        assert_eq!(agl_lookup(b"negationslash"), Some('\u{0338}'));
        assert_eq!(agl_lookup(b"Delta1"), Some('\u{0394}'));
        assert_eq!(agl_lookup(b"Cdotaccent"), Some('\u{010A}'));
        assert_eq!(agl_lookup(b"SI"), Some('\u{000F}'));
        assert_eq!(agl_lookup(b"Omega1"), Some('\u{03A9}'));
        assert_eq!(agl_lookup(b"bracketleftbig"), Some('['));
        assert_eq!(agl_lookup(b"Amacron"), Some('\u{0100}'));
        assert_eq!(agl_lookup(b"DC2"), Some('\u{0012}'));
        assert_eq!(agl_lookup(b"openbullet"), Some('\u{25E6}'));
        assert_eq!(agl_lookup(b"nosuchglyph"), None);
    }

    #[test]
    fn full_agl_and_tex_tables_fill_the_curated_tables_gaps() {
        // Expected values read from Adobe's glyphlist.txt and
        // lcdf-typetools' texglyphlist.txt - the files the generated
        // tables come from - not from this module's own output.
        assert_eq!(glyph_to_string(b"cedilla").as_deref(), Some("\u{00B8}"));
        assert_eq!(glyph_to_string(b"tildecomb").as_deref(), Some("\u{0303}"));
        assert_eq!(
            glyph_to_string(b"reflexsubset").as_deref(),
            Some("\u{2286}")
        );
        assert_eq!(
            glyph_to_string(b"dalethatafpatah").as_deref(),
            Some("\u{05D3}\u{05B2}")
        );
        assert_eq!(
            glyph_to_string(b"angbracketleft").as_deref(),
            Some("\u{27E8}")
        );
        assert_eq!(
            glyph_to_string(b"turnstileleft").as_deref(),
            Some("\u{22A2}")
        );
        // The three curated entries Adobe's list contradicted were
        // removed, so the AGL answers for them now: `propersubset` is
        // U+2282 SUBSET OF, not U+228A (subset with not-equal).
        assert_eq!(
            glyph_to_string(b"propersubset").as_deref(),
            Some("\u{2282}")
        );
        assert_eq!(
            glyph_to_string(b"propersuperset").as_deref(),
            Some("\u{2283}")
        );
        assert_eq!(glyph_to_string(b"telephone").as_deref(), Some("\u{2121}"));
        // Deliberate curated divergences still win over the AGL...
        assert_eq!(glyph_to_string(b"Delta").as_deref(), Some("\u{0394}"));
        assert_eq!(glyph_to_string(b"zerooldstyle").as_deref(), Some("0"));
        // ...Private Use Area names stay unknown...
        assert_eq!(glyph_to_string(b"FFsmall"), None);
        assert_eq!(glyph_to_string(b"radicalex"), None);
        // ...except the Symbol font's delimiter pieces, which Unicode
        // 3.2 gave real characters.
        assert_eq!(glyph_to_string(b"bracelefttp").as_deref(), Some("\u{23A7}"));
        assert_eq!(
            glyph_to_string(b"bracketlefttp").as_deref(),
            Some("\u{23A1}")
        );
        assert_eq!(glyph_to_string(b"arrowvertex").as_deref(), Some("\u{23D0}"));
    }

    #[test]
    fn generated_glyph_tables_are_strictly_sorted_for_binary_search() {
        for table in [&AGL_GLYPHS[..], &SYMBOL_PIECE_GLYPHS[..], &TEX_GLYPHS[..]] {
            assert!(
                table
                    .windows(2)
                    .all(|w| w[0].0.as_bytes() < w[1].0.as_bytes())
            );
        }
        assert_eq!(AGL_GLYPHS.len(), 4089);
        assert_eq!(SYMBOL_PIECE_GLYPHS.len(), 22);
        assert_eq!(TEX_GLYPHS.len(), 264);
    }

    #[test]
    fn standard_symbolic_encodings_resolve_every_code_they_assign() {
        assert_eq!(SYMBOL_ENCODING.iter().flatten().count(), 189);
        assert_eq!(ZAPF_DINGBATS_ENCODING.iter().flatten().count(), 202);
        assert!(
            ZAPF_DINGBATS_GLYPHS
                .windows(2)
                .all(|w| w[0].0.as_bytes() < w[1].0.as_bytes())
        );
        // Every Symbol name resolves through the ordinary chain, except
        // `radicalex`, whose only mapping anywhere is Private Use.
        for name in SYMBOL_ENCODING.iter().flatten() {
            assert_eq!(
                difference_glyph_text(name, false).is_none(),
                *name == b"radicalex".as_slice(),
                "{}",
                String::from_utf8_lossy(name)
            );
        }
        // ZapfDingbats names resolve only in a ZapfDingbats font.
        for name in ZAPF_DINGBATS_ENCODING.iter().flatten() {
            assert!(difference_glyph_text(name, true).is_some());
            if *name != b"space".as_slice() {
                assert!(difference_glyph_text(name, false).is_none());
            }
        }
        assert_eq!(
            difference_glyph_text(b"a20", true).as_deref(),
            Some("\u{2714}")
        );
        assert_eq!(
            difference_glyph_text(b"a89", true).as_deref(),
            Some("\u{2768}")
        );
    }

    #[test]
    fn base_font_name_strips_only_a_real_subset_tag() {
        let dict =
            |name: &[u8]| BTreeMap::from([(b"BaseFont".to_vec(), PdfObj::Name(name.to_vec()))]);
        assert_eq!(
            base_font_name(&dict(b"ABCDEF+ZapfDingbats")),
            Some(b"ZapfDingbats".as_slice())
        );
        assert_eq!(base_font_name(&dict(b"Symbol")), Some(b"Symbol".as_slice()));
        // Lowercase letters or the wrong length aren't a subset tag.
        assert_eq!(
            base_font_name(&dict(b"abcdef+Symbol")),
            Some(b"abcdef+Symbol".as_slice())
        );
        assert_eq!(
            base_font_name(&dict(b"ABCDE+Symbol")),
            Some(b"ABCDE+Symbol".as_slice())
        );
    }

    #[test]
    fn symbol_piece_glyphs_only_fill_names_no_other_table_resolves() {
        // Each entry must be a name the other tables leave unknown (so
        // lookup order can't matter), and must map to one real, non-
        // Private-Use character - a PUA value would be the AGL's own
        // answer, which is exactly what this table replaces.
        for (name, text) in SYMBOL_PIECE_GLYPHS {
            let bytes = name.as_bytes();
            assert!(agl_lookup(bytes).is_none(), "{name}");
            assert!(
                generated_glyph_lookup(&AGL_GLYPHS, bytes).is_none(),
                "{name}"
            );
            assert!(
                generated_glyph_lookup(&TEX_GLYPHS, bytes).is_none(),
                "{name}"
            );
            let mut chars = text.chars();
            let c = chars.next().unwrap();
            assert!(chars.next().is_none(), "{name}");
            assert!(!('\u{E000}'..='\u{F8FF}').contains(&c), "{name}");
            assert_eq!(glyph_to_string(bytes).as_deref(), Some(text));
        }
        // The six serif/sans-serif names the same vendor-mapping join
        // yields are curated already, with the join's own values.
        for (name, c) in [
            ("copyrightsans", '\u{00A9}'),
            ("copyrightserif", '\u{00A9}'),
            ("registersans", '\u{00AE}'),
            ("registerserif", '\u{00AE}'),
            ("trademarksans", '\u{2122}'),
            ("trademarkserif", '\u{2122}'),
        ] {
            assert_eq!(agl_lookup(name.as_bytes()), Some(c), "{name}");
        }
    }

    #[test]
    fn underscore_components_follow_the_agl_specification() {
        assert_eq!(
            glyph_to_string(b"G_tildecomb").as_deref(),
            Some("G\u{0303}")
        );
        assert_eq!(glyph_to_string(b"T_h.swash").as_deref(), Some("Th"));
        // The spec's own worked example, minus its multi-group `uni`
        // component (single-group `uni` names are what this supports).
        assert_eq!(
            glyph_to_string(b"Lcommaaccent_uni20AC_u1040C.alternate").as_deref(),
            Some("\u{013B}\u{20AC}\u{1040C}")
        );
        // Unlike the spec (empty string), an empty or unknown
        // component leaves the whole name unknown.
        assert_eq!(glyph_to_string(b"T_"), None);
        assert_eq!(glyph_to_string(b"a__b"), None);
        assert_eq!(glyph_to_string(b"T_foo"), None);
    }

    #[test]
    fn every_standard_encoding_glyph_name_resolves() {
        // `cedilla` (0xCB) fell through to U+FFFD before the full AGL.
        for (code, name) in STANDARD_ENCODING.iter().enumerate() {
            if let Some(name) = name {
                assert!(
                    glyph_to_string(name).is_some(),
                    "code {code} /{}",
                    String::from_utf8_lossy(name)
                );
            }
        }
    }

    /// A hand-built 114-byte CFF (two custom strings, a format 0
    /// charset, a format 0 encoding *with supplements*, 2-byte INDEX
    /// offsets) - the one encoding shape no real corpus font used.
    /// fontTools reads it as {65: Gamma, 66: eacute, 67: zzzcustom,
    /// 97: eacute, 98: Gamma}, the expected value below.
    const CFF_WITH_SUPPLEMENTS: &str = "01000402000102000100074d696e4346460001020001001e1d0000004e0f1d00000055101d00000061111d000000001d000000721200020200010006000f47616d6d617a7a7a637573746f6d000000018700cf01888003414243026100cf620187000402000100020003000400050e0e0e0e";

    fn hex_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn assigned(names: &[Option<Vec<u8>>]) -> Vec<(usize, String)> {
        names
            .iter()
            .enumerate()
            .filter_map(|(c, n)| {
                n.as_ref()
                    .map(|n| (c, String::from_utf8_lossy(n).into_owned()))
            })
            .collect()
    }

    #[test]
    fn cff_encoding_reads_custom_strings_and_supplements() {
        let names = cff_builtin_encoding(&hex_bytes(CFF_WITH_SUPPLEMENTS))
            .unwrap()
            .unwrap();
        let expected: Vec<(usize, String)> = [
            (65, "Gamma"),
            (66, "eacute"),
            (67, "zzzcustom"),
            (97, "eacute"),
            (98, "Gamma"),
        ]
        .iter()
        .map(|&(c, n)| (c, n.to_string()))
        .collect();
        assert_eq!(assigned(&names), expected);
    }

    #[test]
    fn cff_encoding_of_a_cid_keyed_program_is_none() {
        // The same font with `ROS` (12 30) in its Top DICT.
        let cid = hex_bytes(
            "01000402000102000100074d696e4346460001020001002f1d000001871d000001881d000000000c1e1d0000005f0f1d00000066101d0000006b111d000000001d0000007c1200020200010006000f47616d6d617a7a7a637573746f6d000000018700cf01880003414243000402000100020003000400050e0e0e0e",
        );
        assert!(cff_builtin_encoding(&cid).unwrap().is_none());
    }

    #[test]
    fn cff_encoding_errors_cleanly_on_every_truncation() {
        let full = hex_bytes(CFF_WITH_SUPPLEMENTS);
        for len in 0..full.len() {
            // Never a panic; an early cut is an error, a late one
            // (inside the unused CharStrings data) may still parse.
            let _ = cff_builtin_encoding(&full[..len]);
        }
        assert!(cff_builtin_encoding(&full[..40]).is_err());
    }

    #[test]
    fn cff_dict_decodes_every_operand_form() {
        // 28: i16, 29: i32, 32-246: one byte, 247-250 / 251-254: two
        // bytes, 30: a real (1.5, consumed and recorded as 0), and a
        // two-byte `12 7` operator.
        let dict = cff_dict(&[
            28, 0x01, 0x00, 15, 29, 0x00, 0x00, 0x01, 0x00, 16, 139, 247, 0x00, 251, 0x00, 17, 30,
            0x1A, 0x5F, 12, 7,
        ])
        .unwrap();
        assert_eq!(dict[&15], vec![256]);
        assert_eq!(dict[&16], vec![256]);
        assert_eq!(dict[&17], vec![0, 108, -108]);
        assert_eq!(dict[&1207], vec![0]);
        assert!(cff_dict(&[22]).is_err());
        assert!(cff_dict(&[28, 0x01]).is_err());
    }

    #[test]
    fn type1_encoding_reads_the_vector_and_skips_decoys() {
        let clear = b"%!PS-AdobeFont-1.0: T\n% /Encoding StandardEncoding def\n/FontInfo 1 dict dup begin /Notice (/Encoding StandardEncoding def \\) (x)) def end\n/Encoding 256 array\n0 1 255 {1 index exch /.notdef put} for\ndup 65 /Gamma put\ndup 66 /eacute put\ndup 67 /.notdef put\nreadonly def\ncurrentfile eexec\n";
        let mut data = clear.to_vec();
        data.extend_from_slice(&[0xFF, 0x00, 0x13]);
        let expected = vec![(65, "Gamma".to_string()), (66, "eacute".to_string())];
        // By /Length1, and by falling back to the `eexec` keyword.
        assert_eq!(
            assigned(&type1_builtin_encoding(&data, Some(clear.len())).unwrap()),
            expected
        );
        assert_eq!(
            assigned(&type1_builtin_encoding(&data, None).unwrap()),
            expected
        );
        // A PFB-wrapped program (segment marker, type 1, u32 length).
        let mut pfb = vec![0x80, 0x01];
        pfb.extend_from_slice(&(clear.len() as u32).to_le_bytes());
        pfb.extend_from_slice(clear);
        assert_eq!(
            assigned(&type1_builtin_encoding(&pfb, None).unwrap()),
            expected
        );
    }

    #[test]
    fn type1_encoding_reads_standard_encoding_and_refuses_the_unreadable() {
        let names = type1_builtin_encoding(b"/Encoding StandardEncoding def", None).unwrap();
        assert_eq!(names[0x41].as_deref(), Some(b"A".as_slice()));
        assert_eq!(names[0xAE].as_deref(), Some(b"fi".as_slice()));
        assert!(type1_builtin_encoding(b"/FontName /X def", None).is_err());
        assert!(type1_builtin_encoding(b"/Encoding ISOLatin1Encoding def", None).is_err());
    }

    #[test]
    fn uni_names_decode_codepoints_and_reject_bad_shapes() {
        assert_eq!(uni_name_to_char(b"uni2010"), Some('\u{2010}'));
        assert_eq!(uni_name_to_char(b"u0041"), Some('A'));
        // Lone surrogate: not a character, so not a decoding.
        assert_eq!(uni_name_to_char(b"uniD834"), None);
        assert_eq!(uni_name_to_char(b"uni201"), None);
        assert_eq!(uni_name_to_char(b"udieresis"), None);
    }

    #[test]
    fn winansi_covers_ascii_latin1_and_the_cp1252_window() {
        assert_eq!(winansi_decode(0x41), 'A');
        assert_eq!(winansi_decode(0xE9), '\u{00E9}');
        assert_eq!(winansi_decode(0x80), '\u{20AC}');
        assert_eq!(winansi_decode(0x93), '\u{201C}');
        assert_eq!(winansi_decode(0x81), '\u{FFFD}');
    }

    #[test]
    fn standard_encoding_matches_pdfminers_own_independent_table() {
        // Every expected value cross-checked against `pdfminer`'s
        // own `encodingdb.ENCODING` (a real, separate implementation)
        // before being hardcoded here - including StandardEncoding's
        // own well-known "gotchas" that a naive ASCII assumption
        // would get wrong: 0x27/0x60 are curly quotes, not a plain
        // apostrophe/backtick, and the real apostrophe lives at 0xA9
        // instead.
        let decode = |b: u8| {
            STANDARD_ENCODING[b as usize]
                .and_then(glyph_to_string)
                .unwrap_or_else(|| "\u{FFFD}".to_string())
        };
        assert_eq!(decode(0x41), "A");
        assert_eq!(decode(0x61), "a");
        assert_eq!(decode(0x20), " ");
        assert_eq!(decode(0x27), "\u{2019}"); // quoteright, not '
        assert_eq!(decode(0x60), "\u{2018}"); // quoteleft, not `
        assert_eq!(decode(0xA9), "'"); // quotesingle - the real apostrophe
        assert_eq!(decode(0xAE), "\u{FB01}"); // fi ligature
        assert_eq!(decode(0xAF), "\u{FB02}"); // fl ligature
        assert_eq!(decode(0xE1), "\u{00C6}"); // AE
        assert_eq!(decode(0xF5), "\u{0131}"); // dotlessi
        assert_eq!(decode(0x00), "\u{FFFD}"); // unmapped control code
        assert_eq!(decode(0x80), "\u{FFFD}"); // unmapped in this range
    }

    #[test]
    fn macroman_matches_iconv_verified_anchors_including_the_0xdb_fix() {
        assert_eq!(macroman_decode(0x41), 'A');
        assert_eq!(macroman_decode(0x80), '\u{00C4}');
        // `0xDB` was transcribed as U+00A4 first and corrected to
        // U+20AC by the `iconv -f MACROMAN` oracle check.
        assert_eq!(macroman_decode(0xDB), '\u{20AC}');
        assert_eq!(macroman_decode(0xF0), '\u{F8FF}');
    }

    #[test]
    fn utf16be_handles_pairs_and_lone_surrogates() {
        assert_eq!(utf16be_to_string(&[0x00, 0x41]), "A");
        // U+1D11E (musical G clef) as a real surrogate pair.
        assert_eq!(utf16be_to_string(&[0xD8, 0x34, 0xDD, 0x1E]), "\u{1D11E}");
        assert_eq!(utf16be_to_string(&[0xD8, 0x34]), "\u{FFFD}");
    }

    #[test]
    fn tounicode_reads_bfchar_and_bfrange() {
        let tpath = Path::new("test");
        let cmap = b"/CIDInit /ProcSet findresource begin\n2 beginbfchar\n<00> <0041>\n<01> <0042>\nendbfchar\n1 beginbfrange\n<10> <12> <0061>\nendbfrange\nendcmap\n";
        let map = parse_tounicode(cmap, "F1", tpath).unwrap();
        assert_eq!(map.get(b"\x00".as_slice()).map(String::as_str), Some("A"));
        assert_eq!(map.get(b"\x11".as_slice()).map(String::as_str), Some("b"));
        assert_eq!(map.len(), 5);
    }

    #[test]
    fn tounicode_rejects_an_oversized_range() {
        let tpath = Path::new("test");
        let cmap = b"1 beginbfrange\n<000000> <FFFFFF> <0000>\nendbfrange\n";
        assert!(parse_tounicode(cmap, "F1", tpath).is_err());
    }
}

/// A PDF transformation matrix `[a b c d e f]` (ISO 32000-1 8.3.3):
/// a point `(x, y)` maps to `(a*x + c*y + e, b*x + d*y + f)`.
type Matrix = [f64; 6];

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `m1 × m2`: apply `m1`, then `m2` - the order the spec writes every
/// concatenation in (`cm` is `M × CTM`, `Td` is `T × Tlm`).
fn mat_mul(m1: &Matrix, m2: &Matrix) -> Matrix {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

fn translate(tx: f64, ty: f64) -> Matrix {
    [1.0, 0.0, 0.0, 1.0, tx, ty]
}

/// Six numeric operands as a matrix (`cm`, `Tm`, a Form's `/Matrix`);
/// `None` for anything else, so a malformed matrix is ignored rather
/// than guessed at.
fn matrix_from(items: &[PdfObj]) -> Option<Matrix> {
    let [a, b, c, d, e, f] = items else {
        return None;
    };
    let m = [
        a.as_num()?,
        b.as_num()?,
        c.as_num()?,
        d.as_num()?,
        e.as_num()?,
        f.as_num()?,
    ];
    m.iter().all(|v| v.is_finite()).then_some(m)
}

/// The text state parameters that move glyphs (ISO 32000-1 9.3): font
/// size (`Tf`), character spacing (`Tc`), word spacing (`Tw`),
/// horizontal scaling (`Tz`, as a fraction), leading (`TL`), and rise
/// (`Ts`). Part of the graphics state, so `q`/`Q` save and restore it
/// along with the font.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TextState {
    size: f64,
    char_spacing: f64,
    word_spacing: f64,
    h_scale: f64,
    leading: f64,
    rise: f64,
}

impl Default for TextState {
    fn default() -> Self {
        TextState {
            size: 1.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            h_scale: 1.0,
            leading: 0.0,
            rise: 0.0,
        }
    }
}

/// One event from a content stream that matters to text, in order:
/// what's shown, and everything that moves where it's shown. Where
/// words and lines break is decided later, from positions
/// (`TextLayout`), not from which operator happened to show a string.
enum CSpan {
    /// A string shown by `Tj`, `TJ`, `'`, or `"`, with the font and
    /// text state current when it was shown.
    Show {
        font: Vec<u8>,
        bytes: Vec<u8>,
        state: TextState,
    },
    /// A `TJ` number, already a horizontal move in unscaled text space
    /// (`-n / 1000 * size * h_scale`, ISO 32000-1 9.4.3).
    Adjust(f64),
    /// `BT`: the text and line matrices reset to identity.
    BeginText,
    /// `Tm`: both matrices set.
    SetMatrix(Matrix),
    /// `Td`, `TD`, `T*`, `'`, `"`: the line matrix moves by
    /// `(tx, ty)` and the text matrix restarts there.
    MoveLine(f64, f64),
    /// `cm`: concatenated onto the current transformation matrix.
    Concat(Matrix),
    /// `q` / `Q`, for the transformation matrix (the font and text
    /// state are saved and restored here, in `content_spans`).
    Save,
    Restore,
    /// A `/Name Do` invocation - resolved against `/Resources
    /// /XObject` by the caller (`render_content_text`), since this
    /// pure syntactic walker has no access to a page's own resources
    /// or the reader needed to look anything up.
    XObjectRef(Vec<u8>),
    /// `BMC` / `BDC`: a marked-content sequence opens (ISO 32000-1
    /// 14.6). A `BDC` property list rides along - an inline
    /// dictionary, or a name to look up in `/Resources /Properties` -
    /// for its `/ActualText` (14.9.4); `BMC` has none.
    BeginMarked(Option<PdfObj>),
    /// `EMC`: the innermost open marked-content sequence closes.
    EndMarked,
}

/// How deep `q` nests before saving stops: past this, graphics state
/// is no longer saved rather than growing without bound (a later `Q`
/// then restores the deepest state kept).
const MAX_GSTATE_DEPTH: usize = 1024;

/// How far past the ink of one glyph the next must start, on the same
/// line and in a different string, to begin a new word with no space
/// glyph between them: this fraction of the font size. Kerning and `TJ`
/// letter adjustments stay under it (TeX's kerns reach about 0.08 em),
/// and interword gaps clear it (a justified TeX space shrinks to about
/// 0.22 em, a `TJ` word gap is usually 0.25-0.33 em). Calibrated
/// against PDFium's word boundaries on the real corpus (see the
/// docs/history entry for this pass); pdf.js uses 0.102.
const WORD_GAP: f64 = 0.13;

/// A gap at most this fraction of the font size is no gap at all,
/// even with a space glyph in it: the space is drawn over the letters
/// around it (PowerPoint's SmartArt, for one, shows tiny spaces from
/// another font on top of a word). pdf.js's `NOT_A_SPACE_FACTOR`.
const NOT_A_SPACE: f64 = 0.03;

/// Where the last visible glyph was drawn, in device space - enough to
/// tell what separates it from the next one (`measure_gap`).
#[derive(Clone, Copy, Debug)]
struct LastGlyph {
    /// Where it's drawn from (its origin).
    start: (f64, f64),
    /// Whether it's a CJK character - the only kind written in
    /// stacked columns (see `stacked_below`).
    cjk: bool,
    /// Where its ink ends: its origin plus its advance, without the
    /// character or word spacing after it (that moves the next glyph,
    /// not this one).
    end: (f64, f64),
    /// The unit vector its text advanced along.
    dir: (f64, f64),
    /// Its font size, the unit every gap is measured in.
    em: f64,
}

/// What goes between two glyphs in the extracted text, weakest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    #[default]
    None,
    Space,
    NewLine,
}

/// How far apart two glyphs are drawn, classified: a different line; a
/// gap too wide for kerning (or a jump back of more than half the font
/// size); a narrow gap that's a word break only if a space glyph fills
/// it; or glyphs that touch or overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Measured {
    NewLine,
    Wide,
    Narrow,
    Touching,
}

/// Measures the gap between the last visible glyph and one starting at
/// `start` (advancing along `dir`, in a font of size `em`), by where
/// each is drawn rather than which operator drew it - the way a reader
/// sees the page, and what PDFium and pdf.js do. A different direction,
/// or a baseline more than half the larger font size away, is a new
/// line; along the line, the gap is measured from the last glyph's ink.
fn measure_gap(last: &LastGlyph, start: (f64, f64), dir: (f64, f64), em: f64) -> Measured {
    let em = last.em.max(em);
    if !(em.is_finite() && em > 1e-9) {
        // A zero-size font gives no scale to measure by.
        return Measured::Wide;
    }
    if last.dir.0 * dir.0 + last.dir.1 * dir.1 < 0.99 {
        return Measured::NewLine;
    }
    let (dx, dy) = (start.0 - last.end.0, start.1 - last.end.1);
    let along = (dx * last.dir.0 + dy * last.dir.1) / em;
    let across = (dy * last.dir.0 - dx * last.dir.1) / em;
    if across.abs() > 0.5 {
        Measured::NewLine
    } else if along > WORD_GAP || along < -0.5 {
        Measured::Wide
    } else if along > NOT_A_SPACE {
        Measured::Narrow
    } else {
        Measured::Touching
    }
}

/// A CJK ideograph, kana, Hangul syllable/jamo, or CJK/fullwidth
/// punctuation - the scripts written in vertical columns.
fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
            0x1100..=0x11FF | 0x2E80..=0x2FDF | 0x3000..=0x303F | 0x3040..=0x30FF
            | 0x3130..=0x318F | 0x31F0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF
            | 0x20000..=0x3FFFF)
}

/// A right-to-left letter (Unicode bidi class R or AL): Hebrew,
/// Arabic, Syriac, Thaana, N'Ko, and their presentation forms.
fn is_rtl(c: char) -> bool {
    matches!(u32::from(c),
            0x0590..=0x05FF | 0x0600..=0x065F | 0x066A..=0x06EF | 0x06FA..=0x08FF
            | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Whether `glyph` continues `last` one line down in a vertical column:
/// both CJK, drawn at the same position across the line and between
/// 0.8 and 1.3 em below it. That's how LibreOffice (and other writers
/// without vertical fonts) set vertical Japanese/Chinese - one
/// horizontal glyph per position, stepping down - and read by baseline
/// alone each glyph would be a line of its own. A table's single-digit
/// cells never qualify: they aren't CJK.
fn stacked_below(last: &LastGlyph, start: (f64, f64), glyph: &LastGlyph) -> bool {
    if !(last.cjk && glyph.cjk) || last.dir.0 * glyph.dir.0 + last.dir.1 * glyph.dir.1 < 0.99 {
        return false;
    }
    let em = last.em.max(glyph.em);
    if !(em.is_finite() && em > 1e-9) {
        return false;
    }
    let (dx, dy) = (start.0 - last.start.0, start.1 - last.start.1);
    let along = (dx * last.dir.0 + dy * last.dir.1) / em;
    let across = (dy * last.dir.0 - dx * last.dir.1) / em;
    along.abs() < 0.3 && (-1.3..=-0.8).contains(&across)
}

/// Reorders one line of right-to-left or mixed text from the visual
/// order glyphs are drawn in (left to right) to logical reading order,
/// with the Unicode Bidirectional Algorithm's level resolution and
/// reordering (UAX #9: rules W1-W7 simplified, N1-N2, L2) run over the
/// visual string - the same reversible shortcut pdf.js takes. The
/// paragraph direction is `base` when the caller knows it, else
/// right-to-left when at least 30% of its letters are (pdf.js's
/// threshold, over letters rather than all characters). European digits keep their own left-to-right
/// order inside a right-to-left run, Arabic-Indic digits too, and
/// neutrals (spaces, punctuation) take the direction of the strong
/// characters around them. Mirrored brackets aren't swapped.
fn bidi_visual_to_logical(line: &str, base: Option<u8>) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum Class {
        L,
        R,
        Num,
        Neutral,
    }
    let chars: Vec<char> = line.chars().collect();
    let class = |c: char| {
        if is_rtl(c) {
            Class::R
        } else if c.is_ascii_digit()
            || ('\u{0660}'..='\u{0669}').contains(&c)
            || ('\u{06F0}'..='\u{06F9}').contains(&c)
        {
            Class::Num
        } else if c.is_alphabetic() {
            Class::L
        } else {
            Class::Neutral
        }
    };
    let classes: Vec<Class> = chars.iter().map(|&c| class(c)).collect();
    let rtl_count = classes.iter().filter(|&&k| k == Class::R).count();
    if rtl_count == 0 {
        return line.to_string();
    }
    let ltr_count = classes.iter().filter(|&&k| k == Class::L).count();
    let base: u8 = base.unwrap_or(if rtl_count * 10 >= (rtl_count + ltr_count) * 3 {
        1
    } else {
        0
    });
    // Strong direction for neutral resolution: numbers count as
    // right-to-left (N1).
    let strong = |k: Class| match k {
        Class::L => Some(false),
        Class::R | Class::Num => Some(true),
        Class::Neutral => None,
    };
    let mut levels = vec![base; chars.len()];
    for i in 0..chars.len() {
        levels[i] = match classes[i] {
            Class::R => base | 1,
            Class::L => (base + 1) & !1,
            Class::Num => {
                // A number inside right-to-left text keeps its digits
                // left to right one level up (W2, I2).
                let prev_rtl = classes[..i]
                    .iter()
                    .rev()
                    .find_map(|&k| match k {
                        Class::L => Some(false),
                        Class::R => Some(true),
                        _ => None,
                    })
                    .unwrap_or(base == 1);
                if base == 1 || prev_rtl { 2 } else { 0 }
            }
            Class::Neutral => {
                let before = classes[..i].iter().rev().find_map(|&k| strong(k));
                let after = classes[i + 1..].iter().find_map(|&k| strong(k));
                match (before, after) {
                    (Some(a), Some(b)) if a == b => {
                        if a {
                            base | 1
                        } else {
                            (base + 1) & !1
                        }
                    }
                    _ => base,
                }
            }
        };
    }
    // A neutral between two digits of one number stays with it
    // (`1,234`, `12:30`).
    for i in 1..chars.len().saturating_sub(1) {
        if classes[i] == Class::Neutral
            && !chars[i].is_whitespace()
            && classes[i - 1] == Class::Num
            && classes[i + 1] == Class::Num
        {
            levels[i] = levels[i - 1];
        }
    }
    let max = levels.iter().copied().max().unwrap_or(0);
    let mut out = chars;
    for level in (1..=max).rev() {
        let mut i = 0;
        while i < out.len() {
            if levels[i] >= level {
                let j = (i..out.len())
                    .find(|&j| levels[j] < level)
                    .unwrap_or(out.len());
                out[i..j].reverse();
                levels[i..j].reverse();
                i = j;
            } else {
                i += 1;
            }
        }
    }
    out.into_iter().collect()
}

/// Decodes a PDF text string (ISO 32000-1 7.9.2.2; ISO 32000-2 adds
/// UTF-8): UTF-16BE after a `FE FF` byte order mark, UTF-8 after
/// `EF BB BF`, and PDFDocEncoding otherwise. A `FF FE` mark (UTF-16LE)
/// is read too, as PDFium and pdf.js both do - writers emit it though
/// the spec doesn't allow it. An unpaired surrogate or invalid UTF-8
/// reads as U+FFFD, and a dangling odd byte of UTF-16 is dropped. A
/// language escape (`ESC` code `ESC`, 7.9.2.2) is dropped - through
/// the end of the string if its closing `ESC` is missing, as in pdf.js
/// and PDFium. PDFDocEncoding has no escape: its 0x1B is a dot accent.
fn decode_text_string(bytes: &[u8]) -> String {
    fn utf16(units: impl Iterator<Item = u16>) -> String {
        char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect()
    }
    let unicode = if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        utf16(
            rest.as_chunks::<2>()
                .0
                .iter()
                .map(|&p| u16::from_be_bytes(p)),
        )
    } else if let Some(rest) = bytes.strip_prefix(b"\xFF\xFE") {
        utf16(
            rest.as_chunks::<2>()
                .0
                .iter()
                .map(|&p| u16::from_le_bytes(p)),
        )
    } else if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        String::from_utf8_lossy(rest).into_owned()
    } else {
        return bytes.iter().map(|&b| pdfdoc_char(b)).collect();
    };
    let mut in_escape = false;
    unicode
        .chars()
        .filter(|&c| {
            if c == '\u{1B}' {
                in_escape = !in_escape;
                return false;
            }
            !in_escape
        })
        .collect()
}

/// One PDFDocEncoding byte (ISO 32000-1 Annex D.2): Latin-1 except the
/// spacing accents at 0x18-0x1F, typographic punctuation and a few
/// letters at 0x80-0x9E, and the euro sign at 0xA0. The three codes the
/// encoding leaves undefined (0x7F, 0x9F, 0xAD) read as U+FFFD.
fn pdfdoc_char(b: u8) -> char {
    const ACCENTS: [char; 8] = [
        '\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}',
        '\u{02DC}',
    ];
    const HIGH: [char; 32] = [
        '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}',
        '\u{2044}', '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}',
        '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}',
        '\u{0141}', '\u{0152}', '\u{0160}', '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}',
        '\u{0153}', '\u{0161}', '\u{017E}', '\u{FFFD}',
    ];
    match b {
        0x18..=0x1F => ACCENTS[usize::from(b - 0x18)],
        0x80..=0x9F => HIGH[usize::from(b - 0x80)],
        0xA0 => '\u{20AC}',
        0x7F | 0xAD => '\u{FFFD}',
        _ => char::from(b),
    }
}

/// ActualText as layout uses it: control characters other than tab,
/// line feed, and carriage return are dropped, and so are the
/// zero-width U+200B and U+FEFF - none of them is text (InDesign writes
/// ActualText of U+0007 and U+0003 over space glyphs, for one).
fn clean_actual_text(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            !(c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
                && !matches!(c, '\u{200B}' | '\u{FEFF}')
        })
        .collect()
}

/// An ActualText string's bytes as layout uses them: decoded and
/// cleaned, or `None` if the result holds U+FFFD. That counts as no
/// ActualText, so the glyphs it covers are read instead: the writer is
/// saying it doesn't know the text, and the glyphs usually do (one real
/// tab leader's ActualText is U+0008 and a U+FFFD per dot).
fn actual_text_from_bytes(bytes: &[u8]) -> Option<String> {
    let text = clean_actual_text(&decode_text_string(bytes));
    (!text.contains('\u{FFFD}')).then_some(text)
}

/// The character a word break is written as: the first space glyph
/// shown in it (a tab or a no-break space stays one), or U+0020 when
/// none was. A line-breaking space (a glyph decoding to a newline, say)
/// is written as U+0020 too: where lines break is decided by where
/// glyphs are drawn, not by what one of them decodes to.
fn break_char(space: Option<char>) -> char {
    match space {
        Some(c)
            if !matches!(
                c,
                '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            ) =>
        {
            c
        }
        _ => ' ',
    }
}

/// `text` split into maximal runs of whitespace and of everything else.
fn whitespace_runs(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let ws = rest.chars().next()?.is_whitespace();
        let end = rest
            .find(|c: char| c.is_whitespace() != ws)
            .unwrap_or(rest.len());
        let (run, tail) = rest.split_at(end);
        rest = tail;
        Some(run)
    })
}

/// ActualText standing in for every glyph a marked-content sequence
/// draws (ISO 32000-1 14.9.4).
#[derive(Clone, Debug)]
struct Replacement {
    /// The text, until it's written at the sequence's first glyph.
    text: String,
    placed: bool,
    /// Whether it wrote a visible character: the sequence's later
    /// glyphs then move where the last visible glyph ends, so the gap
    /// to the text after the sequence is measured from its end.
    extends: bool,
}

/// A page's extracted text, built glyph by glyph in content-stream
/// order. Space glyphs are held back rather than written: whether a
/// word break goes between two visible glyphs is decided when the
/// second arrives, from where both are drawn and which space glyphs
/// were shown between them. A space glyph shown in the same string as
/// either neighbour is the producer's own word separator and always
/// counts - OCR text layers draw each word to its scanned box, so a
/// word can end past the start of the next, and only its trailing
/// space says where one word stops. Otherwise the geometry decides, the
/// way pdf.js does: a wide gap is a word break, a narrow one only with
/// a space glyph (shown in a string of its own) in it, and glyphs that
/// touch are one word even across such a space - PowerPoint's SmartArt
/// draws tiny spaces from another font on top of its words. Within one
/// string, only a space glyph breaks a word, so letter-spaced text (a
/// large `Tc`) is never split into letters. A word break is one
/// character however many space glyphs made it, as in PDFium and
/// pdf.js. One layout serves a page and every Form XObject it invokes,
/// so a Form's text joins the page's by position too.
///
/// ActualText (`begin_replacement`) stands in for every glyph of a
/// marked-content sequence: it's written once, at the sequence's first
/// glyph, the way that glyph would have been; whitespace in it is the
/// producer's own separator, so it always breaks the word; and the
/// sequence's other glyphs only move where the text after it is
/// measured from. Text that's empty once cleaned makes the glyphs
/// invisible, as the spec reads, and a sequence that draws no glyph
/// contributes nothing.
#[derive(Default)]
struct TextLayout {
    out: String,
    /// The last visible (non-whitespace) glyph.
    last: Option<LastGlyph>,
    /// The first space glyph shown since `last`: a word break that
    /// follows is written as it (a no-break space or a tab stays one),
    /// or as U+0020 when no space glyph was shown.
    space: Option<char>,
    /// Whether a space glyph since `last` was shown in `last`'s own
    /// string.
    space_after_last: bool,
    /// Whether a space glyph was shown in the current string before
    /// any visible glyph of it.
    space_in_string: bool,
    /// Whether the current string has shown a visible glyph, i.e. the
    /// next one continues `last`'s string.
    in_string: bool,
    /// The ActualText standing in for the glyphs being drawn.
    replacement: Option<Replacement>,
    /// Where the current line starts in `out`.
    line_start: usize,
    /// The current line's runs, in drawing order. A run starts at the
    /// line's first glyph and wherever a glyph is drawn back behind the
    /// last one - how right-to-left text arrives, run by run.
    runs: Vec<TextRun>,
}

/// One run of a line (see `TextLayout::runs`): where it starts in the
/// text, where along the line its ink starts and ends, and its font
/// size.
#[derive(Clone, Copy, Debug)]
struct TextRun {
    offset: usize,
    from: f64,
    to: f64,
    em: f64,
}

/// Everything in a `TextLayout` but its text, plus the text's length:
/// what a Form XObject that fails partway rolls back to.
#[derive(Clone)]
struct LayoutMark {
    len: usize,
    last: Option<LastGlyph>,
    space: Option<char>,
    space_after_last: bool,
    space_in_string: bool,
    in_string: bool,
    replacement: Option<Replacement>,
    line_start: usize,
    runs: Vec<TextRun>,
}

impl TextLayout {
    fn mark(&self) -> LayoutMark {
        LayoutMark {
            len: self.out.len(),
            last: self.last,
            space: self.space,
            space_after_last: self.space_after_last,
            space_in_string: self.space_in_string,
            in_string: self.in_string,
            replacement: self.replacement.clone(),
            line_start: self.line_start,
            runs: self.runs.clone(),
        }
    }

    fn roll_back(&mut self, mark: LayoutMark) {
        self.out.truncate(mark.len);
        self.last = mark.last;
        self.space = mark.space;
        self.space_after_last = mark.space_after_last;
        self.space_in_string = mark.space_in_string;
        self.in_string = mark.in_string;
        self.replacement = mark.replacement;
        self.line_start = mark.line_start;
        self.runs = mark.runs;
    }

    /// Ends the current line: a line holding right-to-left letters is
    /// put into visual order - its runs sorted by where they're drawn,
    /// joined with a space only where there's a gap between them - and
    /// then into reading order (`bidi_visual_to_logical`). Its
    /// direction comes from the drawing order when that tells: writers
    /// that draw runs in reading order (LibreOffice) start a
    /// right-to-left line with its rightmost run and a left-to-right one
    /// with its leftmost. A line with no right-to-left letter is left
    /// exactly as laid out.
    fn finish_line(&mut self) {
        let start = self.line_start.min(self.out.len());
        let runs = std::mem::take(&mut self.runs);
        if !self.out[start..].chars().any(is_rtl) {
            return;
        }
        let mut pieces: Vec<(TextRun, &str)> = Vec::new();
        for (i, run) in runs.iter().enumerate() {
            let end = runs
                .get(i + 1)
                .map_or(self.out.len(), |r| r.offset)
                .min(self.out.len());
            if run.offset >= start && run.offset <= end {
                let piece = self.out[run.offset..end].trim();
                if !piece.is_empty() {
                    pieces.push((*run, piece));
                }
            }
        }
        let base = match (pieces.first(), pieces.len()) {
            (Some((first, _)), 2..) => {
                if pieces.iter().all(|(r, _)| r.from <= first.from) {
                    Some(1)
                } else if pieces.iter().all(|(r, _)| r.from >= first.from) {
                    Some(0)
                } else {
                    None
                }
            }
            _ => None,
        };
        let visual = if pieces.is_empty() {
            self.out[start..].to_string()
        } else {
            pieces.sort_by(|a, b| a.0.from.total_cmp(&b.0.from));
            let mut visual = String::new();
            let mut prev: Option<TextRun> = None;
            for (run, piece) in pieces {
                if let Some(p) = prev
                    && (run.from - p.to) / p.em.max(run.em).max(1e-9) > NOT_A_SPACE
                {
                    visual.push(' ');
                }
                visual.push_str(piece);
                prev = Some(run);
            }
            visual
        };
        let logical = bidi_visual_to_logical(&visual, base);
        self.out.truncate(start);
        self.out.push_str(&logical);
    }

    /// The laid-out text, with its last line finished.
    fn finish(mut self) -> String {
        self.finish_line();
        self.out
    }

    /// Starts replacing the glyphs drawn from here on with `text`.
    fn begin_replacement(&mut self, text: String) {
        self.replacement = Some(Replacement {
            text,
            placed: false,
            extends: false,
        });
    }

    /// Stops replacing: the next glyph is laid out as itself again.
    fn end_replacement(&mut self) {
        self.replacement = None;
    }

    fn replacing(&self) -> bool {
        self.replacement.is_some()
    }

    /// Marks the start of a new shown string (a `Tj`, `'`, `"`, or one
    /// string of a `TJ` array).
    fn begin_string(&mut self) {
        self.in_string = false;
        self.space_in_string = false;
    }

    /// Adds one glyph: its `text`, where it `start`s, and where its ink
    /// ends (`glyph`) - or, while ActualText replaces the glyphs being
    /// drawn, the replacement at the first of them and nothing after.
    fn push(&mut self, text: &str, start: (f64, f64), glyph: LastGlyph) {
        let Some(rep) = self.replacement.as_mut() else {
            self.push_glyph(text, start, glyph);
            return;
        };
        if rep.placed {
            if rep.extends
                && let Some(last) = self.last.as_mut()
            {
                last.end = glyph.end;
            }
            return;
        }
        rep.placed = true;
        let text = std::mem::take(&mut rep.text);
        let mut extends = false;
        for run in whitespace_runs(&text) {
            if run.starts_with(char::is_whitespace) {
                self.space = self.space.or(run.chars().next());
                self.space_after_last = true;
            } else if run.chars().any(is_rtl) {
                // ActualText is in reading order, but a line of
                // right-to-left text is laid out in drawing order and
                // reordered when it ends - so the text goes in the way
                // it's drawn (Chrome writes a lam-alef ligature's
                // ActualText as the whole word `ريال`).
                self.push_glyph(&bidi_visual_to_logical(run, Some(1)), start, glyph);
                extends = true;
            } else {
                self.push_glyph(run, start, glyph);
                extends = true;
            }
        }
        if let Some(rep) = self.replacement.as_mut() {
            rep.extends = extends;
        }
    }

    /// Lays out one glyph's own text. A code that decodes to nothing
    /// adds nothing.
    fn push_glyph(&mut self, text: &str, start: (f64, f64), glyph: LastGlyph) {
        if text.is_empty() {
            return;
        }
        if text.chars().all(char::is_whitespace) {
            self.space = self.space.or(text.chars().next());
            if self.in_string {
                self.space_after_last = true;
            } else {
                self.space_in_string = true;
            }
            return;
        }
        let spaced = self.space.is_some();
        let attached = self.space_after_last || self.space_in_string;
        let gap = match self.last.as_ref() {
            None => Gap::None,
            Some(last) => match measure_gap(last, start, glyph.dir, glyph.em) {
                Measured::NewLine if stacked_below(last, start, &glyph) => Gap::None,
                Measured::NewLine => Gap::NewLine,
                _ if attached => Gap::Space,
                _ if self.in_string => Gap::None,
                Measured::Wide => Gap::Space,
                Measured::Narrow if spaced => Gap::Space,
                Measured::Narrow | Measured::Touching => Gap::None,
            },
        };
        // Drawn back behind the last glyph on the same line: a new run.
        let behind = gap != Gap::NewLine
            && self.last.as_ref().is_some_and(|last| {
                let em = last.em.max(glyph.em);
                em > 1e-9
                    && ((start.0 - last.end.0) * last.dir.0 + (start.1 - last.end.1) * last.dir.1)
                        / em
                        < -0.5
            });
        match gap {
            Gap::NewLine => {
                let kept = self
                    .out
                    .trim_end_matches(|c: char| c != '\n' && c.is_whitespace())
                    .len();
                self.out.truncate(kept);
                self.finish_line();
                if !self.out.is_empty() && !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                self.line_start = self.out.len();
            }
            Gap::Space => {
                if !self.out.is_empty() && !self.out.ends_with('\n') {
                    self.out.push(break_char(self.space));
                }
            }
            Gap::None => {}
        }
        let along = |p: (f64, f64)| p.0 * glyph.dir.0 + p.1 * glyph.dir.1;
        if self.runs.is_empty() || behind {
            self.runs.push(TextRun {
                offset: self.out.len(),
                from: along(start),
                to: along(glyph.end),
                em: glyph.em,
            });
        } else if let Some(run) = self.runs.last_mut() {
            run.to = run.to.max(along(glyph.end));
        }
        push_expanding_ligatures(&mut self.out, text);
        self.last = Some(glyph);
        self.space = None;
        self.space_after_last = false;
        self.space_in_string = false;
        self.in_string = true;
    }
}

/// Walks a page content stream's operators, returning the events that
/// matter to text, in order (see `CSpan`). Operands ride a small stack
/// (`12 /F1 Tf`, `(Hello) Tj`); every operator clears it, so memory
/// stays bounded
/// no matter how long the stream is. Only text-relevant operators are
/// interpreted - the hundreds of graphics/marked-content operators are
/// ignored, not errors, since the operator vocabulary is genuinely
/// open-ended and erroring on an unlisted one would fail nearly every
/// real file. A token that is not a well-formed *operand*, by contrast,
/// is a hard error: operands use the real object grammar, so there is
/// no lenient path that could silently mis-tokenize them.
fn content_spans(data: &[u8]) -> Result<Vec<CSpan>> {
    let mut lex = PdfLexer::new(data);
    let mut stack: Vec<PdfObj> = Vec::new();
    let mut cur_font: Vec<u8> = Vec::new();
    let mut state = TextState::default();
    // The text font and text state are part of the graphics state
    // (ISO 32000-1 8.4, 9.3): `q` saves them, `Q` restores them.
    // Without this, a font picked inside `q ... Q` (a checkbox glyph's
    // dingbat font, say) leaked into every show after the `Q` and
    // decoded that text in the wrong font. An unbalanced `Q` is
    // ignored, and saving stops at `MAX_GSTATE_DEPTH`. `Save`/`Restore`
    // still reach the caller, which keeps the transformation matrix on
    // the same terms.
    let mut saved: Vec<(Vec<u8>, TextState)> = Vec::new();
    let mut spans: Vec<CSpan> = Vec::new();
    // Pops a string operand; anything else (or nothing) drops the
    // span, not the page - one malformed text operand is not worth a
    // whole page of otherwise good text.
    fn pop_str(stack: &mut Vec<PdfObj>) -> Option<Vec<u8>> {
        match stack.pop() {
            Some(PdfObj::Str(b)) => Some(b),
            _ => None,
        }
    }
    // The last `n` operands as numbers (`None` if there aren't `n`, or
    // one isn't a number), in the order they were written.
    fn nums<const N: usize>(stack: &[PdfObj]) -> Option<[f64; N]> {
        let tail = stack.get(stack.len().checked_sub(N)?..)?;
        let mut out = [0.0; N];
        for (slot, obj) in out.iter_mut().zip(tail) {
            *slot = obj.as_num().filter(|v| v.is_finite())?;
        }
        Some(out)
    }
    loop {
        lex.skip_ws();
        if lex.exhausted() {
            break;
        }
        let b = lex.data[lex.pos];
        if b == b'\'' || b == b'"' {
            lex.pos += 1;
            // `string '` moves to the next line and shows; `aw ac
            // string "` also sets word and character spacing first.
            if let Some(s) = pop_str(&mut stack) {
                if b == b'"'
                    && let Some([aw, ac]) = nums::<2>(&stack)
                {
                    state.word_spacing = aw;
                    state.char_spacing = ac;
                }
                spans.push(CSpan::MoveLine(0.0, -state.leading));
                spans.push(CSpan::Show {
                    font: cur_font.clone(),
                    bytes: s,
                    state,
                });
            }
            stack.clear();
            continue;
        }
        if b.is_ascii_alphabetic() {
            let mut e = lex.pos;
            while lex
                .data
                .get(e)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'*')
            {
                e += 1;
            }
            let word = lex.data[lex.pos..e].to_vec();
            lex.pos = e;
            match word.as_slice() {
                b"true" => {
                    stack.push(PdfObj::Bool(true));
                    continue;
                }
                b"false" => {
                    stack.push(PdfObj::Bool(false));
                    continue;
                }
                b"null" => {
                    stack.push(PdfObj::Null);
                    continue;
                }
                b"Tj" => {
                    if let Some(s) = pop_str(&mut stack) {
                        spans.push(CSpan::Show {
                            font: cur_font.clone(),
                            bytes: s,
                            state,
                        });
                    }
                }
                b"TJ" => {
                    if let Some(PdfObj::Array(items)) = stack.pop() {
                        for item in items {
                            match item {
                                PdfObj::Str(s) => spans.push(CSpan::Show {
                                    font: cur_font.clone(),
                                    bytes: s,
                                    state,
                                }),
                                other => {
                                    if let Some(n) = other.as_num().filter(|n| n.is_finite()) {
                                        spans.push(CSpan::Adjust(
                                            -n / 1000.0 * state.size * state.h_scale,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                b"Tf" => {
                    // Operands read `font size Tf`: the size sits on
                    // top, so the first pop is the size, not the name
                    // (an earlier draft had these backwards and no
                    // font was ever selected - caught by the first
                    // real file, whose every page then failed).
                    if let (Some(size), Some(PdfObj::Name(n))) = (stack.pop(), stack.pop()) {
                        cur_font = n;
                        if let Some(size) = size.as_num().filter(|s| s.is_finite()) {
                            state.size = size;
                        }
                    }
                }
                b"Tc" => {
                    if let Some([v]) = nums::<1>(&stack) {
                        state.char_spacing = v;
                    }
                }
                b"Tw" => {
                    if let Some([v]) = nums::<1>(&stack) {
                        state.word_spacing = v;
                    }
                }
                b"Tz" => {
                    if let Some([v]) = nums::<1>(&stack) {
                        state.h_scale = v / 100.0;
                    }
                }
                b"TL" => {
                    if let Some([v]) = nums::<1>(&stack) {
                        state.leading = v;
                    }
                }
                b"Ts" => {
                    if let Some([v]) = nums::<1>(&stack) {
                        state.rise = v;
                    }
                }
                b"q" => {
                    if saved.len() < MAX_GSTATE_DEPTH {
                        saved.push((cur_font.clone(), state));
                    }
                    spans.push(CSpan::Save);
                }
                b"Q" => {
                    if let Some((font, st)) = saved.pop() {
                        cur_font = font;
                        state = st;
                    }
                    spans.push(CSpan::Restore);
                }
                b"BT" => spans.push(CSpan::BeginText),
                b"Td" => {
                    if let Some([tx, ty]) = nums::<2>(&stack) {
                        spans.push(CSpan::MoveLine(tx, ty));
                    }
                }
                b"TD" => {
                    if let Some([tx, ty]) = nums::<2>(&stack) {
                        state.leading = -ty;
                        spans.push(CSpan::MoveLine(tx, ty));
                    }
                }
                b"T*" => spans.push(CSpan::MoveLine(0.0, -state.leading)),
                b"Tm" => {
                    let tail = &stack[stack.len().saturating_sub(6)..];
                    if let Some(m) = matrix_from(tail) {
                        spans.push(CSpan::SetMatrix(m));
                    }
                }
                b"cm" => {
                    let tail = &stack[stack.len().saturating_sub(6)..];
                    if let Some(m) = matrix_from(tail) {
                        spans.push(CSpan::Concat(m));
                    }
                }
                b"BI" => {
                    // Inline image: `BI <params> ID <raw bytes> EI`.
                    // Params parse as ordinary objects and are
                    // discarded; the payload itself is skipped by byte
                    // search, never tokenized - it can contain
                    // anything, including parens and brackets that
                    // would desync a real parse. Exactly one whitespace
                    // byte separates `ID` from the payload; `EI` must
                    // sit between whitespace on both sides. A payload
                    // that itself contains that sequence ends early -
                    // accepted, disclosed: no byte search can tell a
                    // real terminator from coincidental image bytes.
                    stack.clear();
                    // Params are `name value` pairs, discarded; `ID`
                    // (exactly those two letters plus a whitespace
                    // separator - `/IDENT` can never match) ends them.
                    loop {
                        lex.skip_ws();
                        if lex.exhausted() {
                            bail!("unterminated inline image in a content stream");
                        }
                        if lex.data[lex.pos..].starts_with(b"ID")
                            && lex
                                .data
                                .get(lex.pos + 2)
                                .is_some_and(|c| c.is_ascii_whitespace())
                        {
                            let f = lex.pos + 2;
                            lex.pos = f + 1;
                            if lex.data.get(f) == Some(&b'\r')
                                && lex.data.get(f + 1) == Some(&b'\n')
                            {
                                lex.pos = f + 2;
                            }
                            break;
                        }
                        lex.parse_object(0).map(|_| ())?;
                        lex.parse_object(0).map(|_| ())?;
                    }
                    let mut found = None;
                    let mut i = lex.pos;
                    while i + 1 < lex.data.len() {
                        if lex.data[i] == b'E'
                            && lex.data[i + 1] == b'I'
                            && i > 0
                            && lex.data[i - 1].is_ascii_whitespace()
                            && (i + 2 >= lex.data.len() || lex.data[i + 2].is_ascii_whitespace())
                        {
                            found = Some(i + 2);
                            break;
                        }
                        i += 1;
                    }
                    lex.pos = found
                        .ok_or_else(|| anyhow!("unterminated inline image in a content stream"))?;
                }
                b"Do" => {
                    // `/Name Do` invokes an XObject - a Form (its own
                    // nested content stream, recursed into by
                    // `render_content_text`, see that function's own
                    // doc comment) or an Image (no text of its own,
                    // silently ignored - which of the two this name
                    // actually names isn't known until the caller
                    // resolves it against `/Resources /XObject`).
                    if let Some(PdfObj::Name(n)) = stack.pop() {
                        spans.push(CSpan::XObjectRef(n));
                    }
                }
                // Every `BMC`/`BDC` is emitted, whatever its operands,
                // so each `EMC` still closes the sequence it belongs to.
                b"BMC" => spans.push(CSpan::BeginMarked(None)),
                b"BDC" => spans.push(CSpan::BeginMarked(
                    stack
                        .pop()
                        .filter(|p| matches!(p, PdfObj::Dict(_) | PdfObj::Name(_))),
                )),
                b"EMC" => spans.push(CSpan::EndMarked),
                _ => {}
            }
            // Every operator consumes its operands, used or not.
            stack.clear();
            continue;
        }
        match lex.parse_object(0) {
            Ok(obj) => stack.push(obj),
            // A well-formed operand can still run off the end of a
            // genuinely truncated stream (a `flate_decode` salvage of
            // a stream that was cut mid-DEFLATE-block, or a file
            // truncated after the fact) - the operand grammar itself
            // stays a hard error everywhere else (see this function's
            // own doc comment), but an error that only surfaces once
            // every remaining byte has already been consumed is
            // exactly what "the stream ends here" looks like, not a
            // malformed token with more real content still to come.
            // Every span already collected is real, complete text -
            // worth keeping rather than losing the whole page over
            // however this stream happened to end.
            Err(_) if lex.exhausted() => break,
            Err(e) => return Err(e),
        }
        if stack.len() > 64 {
            stack.clear();
        }
    }
    Ok(spans)
}

#[cfg(test)]
mod content_tests {
    use super::*;

    fn show_text(data: &[u8]) -> Vec<String> {
        // Test helper: fonts are irrelevant to operator routing, so
        // every span decodes through a WinAnsi table directly.
        let font = PdfFont {
            cmap: HashMap::new(),
            table: {
                let mut t = std::array::from_fn(|_| "\u{FFFD}".to_string());
                for (i, slot) in t.iter_mut().enumerate() {
                    *slot = winansi_decode(i as u8).to_string();
                }
                t
            },
            width: CodeWidth::One,
            advances: Advances::Simple(Box::new([0.5; 256])),
            vertical: None,
        };
        let mut out = Vec::new();
        for span in content_spans(data).expect("test content must parse") {
            if let CSpan::Show { bytes, .. } = span {
                out.push(font.decode(&bytes).0);
            }
        }
        out
    }

    fn shown_fonts(data: &[u8]) -> Vec<String> {
        content_spans(data)
            .unwrap()
            .into_iter()
            .filter_map(|span| match span {
                CSpan::Show { font, .. } => Some(String::from_utf8_lossy(&font).into_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn q_and_capital_q_save_and_restore_the_text_font() {
        // The font picked inside `q ... Q` must not leak past `Q`;
        // nested saves unwind in order; an unbalanced `Q` is ignored.
        assert_eq!(
            shown_fonts(b"BT /F1 9 Tf (a) Tj ET q BT /F2 9 Tf (b) Tj ET Q BT (c) Tj ET"),
            vec!["F1", "F2", "F1"]
        );
        assert_eq!(
            shown_fonts(b"/F1 9 Tf q /F2 9 Tf q /F3 9 Tf (a) Tj Q (b) Tj Q (c) Tj Q Q (d) Tj"),
            vec!["F3", "F2", "F1", "F1"]
        );
    }

    fn font_with(cmap: &[(&[u8], &str)], width: CodeWidth) -> PdfFont {
        PdfFont {
            cmap: cmap
                .iter()
                .map(|(k, v)| (k.to_vec(), v.to_string()))
                .collect(),
            table: std::array::from_fn(|i| winansi_decode(i as u8).to_string()),
            width,
            advances: Advances::Simple(Box::new([0.5; 256])),
            vertical: None,
        }
    }

    #[test]
    fn identity_codes_are_two_bytes_and_unmapped_ones_read_as_one_replacement_char() {
        // A partial ToUnicode: only <0041> is mapped. The old decoder
        // read the unmapped <004C><0056> as NUL, 'L', NUL, 'V'.
        let font = font_with(&[(b"\x00\x41", "i")], CodeWidth::Two);
        assert_eq!(
            font.decode(b"\x00\x41\x00\x4C\x00\x56"),
            ("i\u{FFFD}\u{FFFD}".to_string(), 2)
        );
        // A dangling odd byte is one unmapped code too, never a panic.
        assert_eq!(font.decode(b"\x00\x41\x00"), ("i\u{FFFD}".to_string(), 1));
    }

    #[test]
    fn other_composite_codes_never_fall_back_to_the_single_byte_table() {
        let font = font_with(&[(b"\x81\x40", "\u{3000}")], CodeWidth::Variable);
        assert_eq!(
            font.decode(b"\x81\x40\x41"),
            ("\u{3000}\u{FFFD}".to_string(), 1)
        );
    }

    #[test]
    fn latin_ligatures_expand_exactly_as_nfkc_does() {
        // Expected values from Python's `unicodedata.normalize("NFKC")`.
        assert_eq!(
            expand_latin_ligatures(
                "\u{FB00}\u{FB01}\u{FB02}\u{FB03}\u{FB04}\u{FB05}\u{FB06}".to_string()
            ),
            "fffiflffifflstst"
        );
        assert_eq!(
            expand_latin_ligatures("\u{FB01}nance".to_string()),
            "finance"
        );
        // Everything else passes through untouched.
        assert_eq!(
            expand_latin_ligatures("Æ ſ \u{FB13}".to_string()),
            "Æ ſ \u{FB13}"
        );
        let font = font_with(&[(b"\x01", "\u{FB01}")], CodeWidth::One);
        assert_eq!(font.decode(b"\x01le"), ("file".to_string(), 0));
    }

    #[test]
    fn simple_fonts_count_table_codes_that_read_as_replacement_chars() {
        // WinAnsi leaves 0x81 unassigned; 0x41 is `A`.
        let font = font_with(&[], CodeWidth::One);
        assert_eq!(font.decode(b"A\x81"), ("A\u{FFFD}".to_string(), 1));
    }

    #[test]
    fn tj_tj_array_and_quote_operators_show_text() {
        assert_eq!(show_text(b"BT /F1 12 Tf (Hello) Tj ET"), vec!["Hello"]);
        // `TJ` fragments join without a space; separate `Tj`s don't.
        assert_eq!(
            show_text(b"BT /F1 12 Tf [(Hel) 120 (lo)] TJ (World) Tj ET"),
            vec!["Hel", "lo", "World"]
        );
        assert_eq!(show_text(b"BT (Line) ' ET"), vec!["Line"]);
    }

    #[test]
    fn unknown_operators_are_ignored_not_errors() {
        // Graphics/marked-content/no-op operators with operands must
        // not disturb the text on either side of them.
        assert_eq!(
            show_text(b"BT 1 0 0 1 72 712 cm /F1 12 Tf (A) Tj q 0.5 w (B) Tj Q ET"),
            vec!["A", "B"]
        );
    }

    #[test]
    fn inline_images_skip_arbitrary_bytes() {
        // Payload holds parens, brackets, and a fake `Tj` - none of
        // which may leak into the text.
        assert_eq!(
            show_text(b"BT (A) Tj BI /W 2 /H 1 /BPC 8 ID \x89()\x00] Tj EI (B) Tj ET"),
            vec!["A", "B"]
        );
    }

    #[test]
    fn do_operator_emits_an_xobject_ref_between_direct_shows() {
        // `content_spans` itself has no reader or `/Resources` to
        // resolve `/Name Do` against (that's `render_content_text`'s
        // own job) - it only has to recognize the operator and carry
        // its operand through, in the right position relative to the
        // page's own direct text on either side.
        let spans = content_spans(b"BT (A) Tj ET /Fm0 Do BT (B) Tj ET").unwrap();
        let kinds: Vec<&str> = spans
            .iter()
            .map(|s| match s {
                CSpan::Show { .. } => "show",
                CSpan::BeginText => "bt",
                CSpan::XObjectRef(_) => "xobject",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, vec!["bt", "show", "xobject", "bt", "show"]);
        assert!(matches!(&spans[2], CSpan::XObjectRef(n) if n == b"Fm0"));
    }

    #[test]
    fn quote_operators_start_a_new_line_and_double_quote_sets_the_spacing() {
        // `string '` is `T* string Tj`; `aw ac string "` also sets word
        // and character spacing first (the old walker never showed the
        // string of a `"` at all).
        let spans = content_spans(b"BT 12 TL (a) ' 2 0.5 (b) \" ET").unwrap();
        let shows: Vec<(String, f64, f64)> = spans
            .iter()
            .filter_map(|s| match s {
                CSpan::Show { bytes, state, .. } => Some((
                    String::from_utf8_lossy(bytes).into_owned(),
                    state.word_spacing,
                    state.char_spacing,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(shows, vec![("a".into(), 0.0, 0.0), ("b".into(), 2.0, 0.5)]);
        let moves: Vec<(f64, f64)> = spans
            .iter()
            .filter_map(|s| match s {
                CSpan::MoveLine(x, y) => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(moves, vec![(0.0, -12.0), (0.0, -12.0)]);
    }

    #[test]
    fn tj_numbers_become_moves_scaled_by_font_size_and_horizontal_scaling() {
        // -n / 1000 * size * h_scale: -(-250)/1000 * 10 * 0.5 and
        // -(120)/1000 * 10 * 0.5.
        let spans = content_spans(b"BT /F1 10 Tf 50 Tz [(a) -250 (b) 120] TJ ET").unwrap();
        let moves: Vec<f64> = spans
            .iter()
            .filter_map(|s| match s {
                CSpan::Adjust(a) => Some(*a),
                _ => None,
            })
            .collect();
        assert_eq!(moves, vec![1.25, -0.6]);
    }

    #[test]
    fn layout_glyphs_places_each_glyph_and_sums_the_advance() {
        // Every glyph 0.5 em; size 10, Tc 1, Tw 2, Tz 50: ink 2.5 each,
        // then the spacing after it (Tw only after the space).
        let font = font_with(&[], CodeWidth::One);
        let state = TextState {
            size: 10.0,
            char_spacing: 1.0,
            word_spacing: 2.0,
            h_scale: 0.5,
            ..TextState::default()
        };
        let mut seen = Vec::new();
        let (advance, unmapped) = font.layout_glyphs(b"a b", &state, |text, pen, ink| {
            seen.push((text.to_string(), pen, ink));
        });
        assert_eq!(
            seen,
            vec![
                ("a".to_string(), 0.0, 2.5),
                (" ".to_string(), 3.0, 2.5),
                ("b".to_string(), 7.0, 2.5),
            ]
        );
        assert_eq!((advance, unmapped), (10.0, 0));
    }

    #[test]
    fn core14_and_cid_widths_resolve_per_code() {
        // Adobe's Helvetica AFM: `A` is 667 units, quotesingle 191.
        let at = |c: char| CORE14_LATIN_CHARS.binary_search(&c).unwrap();
        assert_eq!(HELVETICA_WIDTHS[at('A')], 667);
        assert_eq!(HELVETICA_WIDTHS[at('\'')], 191);
        assert!(CORE14_LATIN_CHARS.windows(2).all(|w| w[0] < w[1]));
        let cid = Advances::Cid {
            default: 1.0,
            segments: vec![(3, 3, 0.25), (10, 20, 0.5)],
        };
        assert_eq!(cid.width(b"\x00\x03", CodeWidth::Two), 0.25);
        assert_eq!(cid.width(b"\x00\x0f", CodeWidth::Two), 0.5);
        assert_eq!(cid.width(b"\x00\x15", CodeWidth::Two), 1.0);
        assert_eq!(cid.width(b"\x00\x04", CodeWidth::Two), 1.0);
        // Only an Identity CMap says which CID a code is.
        assert_eq!(cid.width(b"\x03", CodeWidth::Variable), 1.0);
    }

    #[test]
    fn bidi_reorders_visual_right_to_left_text_into_reading_order() {
        // Visual order in, reading order out; numbers keep their digits.
        assert_eq!(
            bidi_visual_to_logical("ןחבמ הז םלוע םולש", None),
            "שלום עולם זה מבחן"
        );
        assert_eq!(
            bidi_visual_to_logical("Apple רובע םילקש 250 אוה ריחמה", Some(1)),
            "המחיר הוא 250 שקלים עבור Apple"
        );
        assert_eq!(
            bidi_visual_to_logical("The word םולש means peace.", None),
            "The word שלום means peace."
        );
        assert_eq!(
            bidi_visual_to_logical("1,234.50 םוכסה", None),
            "הסכום 1,234.50"
        );
        // Nothing right-to-left: untouched.
        assert_eq!(
            bidi_visual_to_logical("plain (text) 12", None),
            "plain (text) 12"
        );
    }

    #[test]
    fn stacked_cjk_glyphs_join_but_other_stacks_do_not() {
        let glyph = |x: f64, y: f64, cjk: bool| LastGlyph {
            start: (x, y),
            end: (x + 10.0, y),
            dir: (1.0, 0.0),
            em: 10.0,
            cjk,
        };
        let last = glyph(100.0, 700.0, true);
        assert!(stacked_below(
            &last,
            (100.0, 690.0),
            &glyph(100.0, 690.0, true)
        ));
        // Not CJK (a table's digits), too far down, or shifted across.
        assert!(!stacked_below(
            &glyph(100.0, 700.0, false),
            (100.0, 690.0),
            &glyph(100.0, 690.0, false)
        ));
        assert!(!stacked_below(
            &last,
            (100.0, 680.0),
            &glyph(100.0, 680.0, true)
        ));
        assert!(!stacked_below(
            &last,
            (106.0, 690.0),
            &glyph(106.0, 690.0, true)
        ));
    }

    fn ends_at(x: f64, y: f64, em: f64) -> LastGlyph {
        LastGlyph {
            start: (x - em * 0.5, y),
            cjk: false,
            end: (x, y),
            dir: (1.0, 0.0),
            em,
        }
    }

    #[test]
    fn measure_gap_classifies_by_where_glyphs_are_drawn() {
        let last = ends_at(100.0, 700.0, 10.0);
        let across = (1.0, 0.0);
        let m = |x: f64, y: f64| measure_gap(&last, (x, y), across, 10.0);
        assert_eq!(m(100.0, 700.0), Measured::Touching);
        assert_eq!(m(100.2, 700.0), Measured::Touching); // 0.02 em
        assert_eq!(m(97.0, 700.0), Measured::Touching); // overlapping by 0.3 em
        assert_eq!(m(101.0, 700.0), Measured::Narrow); // 0.1 em
        assert_eq!(m(101.0, 704.0), Measured::Narrow); // raised 0.4 em: same line
        assert_eq!(m(102.5, 700.0), Measured::Wide); // 0.25 em
        assert_eq!(m(90.0, 700.0), Measured::Wide); // 1 em back
        assert_eq!(m(50.0, 688.0), Measured::NewLine);
        assert_eq!(
            measure_gap(&last, (101.0, 700.0), (0.0, 1.0), 10.0),
            Measured::NewLine
        );
        // Measured in the larger of the two font sizes.
        let small = ends_at(100.0, 700.0, 5.0);
        assert_eq!(
            measure_gap(&small, (101.0, 700.0), across, 10.0),
            Measured::Narrow
        );
        assert_eq!(
            measure_gap(&small, (101.0, 700.0), across, 5.0),
            Measured::Wide
        );
        // A zero-size font gives nothing to measure by.
        let zero = ends_at(100.0, 700.0, 0.0);
        assert_eq!(
            measure_gap(&zero, (100.0, 700.0), across, 0.0),
            Measured::Wide
        );
    }

    /// Lays out strings of `(text, x, width)` glyphs on one baseline in
    /// a 10-unit font.
    fn lay_out(strings: &[&[(&str, f64, f64)]]) -> String {
        let mut layout = TextLayout::default();
        for glyphs in strings {
            layout.begin_string();
            for &(text, x, w) in *glyphs {
                layout.push(text, (x, 700.0), ends_at(x + w, 700.0, 10.0));
            }
        }
        layout.out
    }

    #[test]
    fn a_space_glyph_in_a_words_own_string_always_breaks_it() {
        // An OCR layer: each word drawn to its scanned box with a
        // trailing space, and the next word starting before it ends.
        assert_eq!(
            lay_out(&[
                &[("P", 0.0, 6.0), ("e", 6.0, 5.0), (" ", 11.0, 2.5)],
                &[("o", 10.0, 5.0), ("f", 15.0, 3.0)],
            ]),
            "Pe of"
        );
        // A leading space in the next word's string counts the same.
        assert_eq!(
            lay_out(&[&[("a", 0.0, 5.0)], &[(" ", 5.0, 2.5), ("b", 5.0, 5.0)]]),
            "a b"
        );
    }

    #[test]
    fn a_space_glyph_alone_counts_only_where_the_glyphs_do_not_touch() {
        // SmartArt: a tiny space shown on its own, over a word.
        assert_eq!(
            lay_out(&[&[("i", 0.0, 2.0)], &[(" ", 1.9, 0.8)], &[("n", 1.8, 5.0)]]),
            "in"
        );
        // A narrow gap (0.1 em) is a word break with a space glyph in
        // it, and kerning without one.
        assert_eq!(
            lay_out(&[&[("a", 0.0, 5.0)], &[(" ", 5.0, 0.5)], &[("b", 6.0, 5.0)]]),
            "a b"
        );
        assert_eq!(lay_out(&[&[("a", 0.0, 5.0)], &[("b", 6.0, 5.0)]]), "ab");
        // A wide gap needs no space glyph at all (TeX never shows one).
        assert_eq!(lay_out(&[&[("a", 0.0, 5.0)], &[("b", 7.5, 5.0)]]), "a b");
    }

    #[test]
    fn one_string_is_never_split_without_a_space_glyph() {
        // Letter-spaced text (a large `Tc`): wide gaps, but one string.
        assert_eq!(lay_out(&[&[("H", 0.0, 7.0), ("I", 10.0, 3.0)]]), "HI");
        // A space glyph in it breaks it, however narrow.
        assert_eq!(
            lay_out(&[&[("a", 0.0, 5.0), (" ", 5.0, 0.5), ("b", 5.5, 5.0)]]),
            "a b"
        );
    }

    #[test]
    fn a_run_of_space_glyphs_is_one_break_written_as_its_first() {
        assert_eq!(
            lay_out(&[&[
                ("a", 0.0, 5.0),
                (" ", 5.0, 2.5),
                (" ", 7.5, 2.5),
                (" ", 10.0, 2.5),
                ("b", 12.5, 5.0),
            ]]),
            "a b"
        );
        assert_eq!(
            lay_out(&[&[("a", 0.0, 5.0), ("\u{a0}", 5.0, 2.5), ("b", 7.5, 5.0)]]),
            "a\u{a0}b"
        );
        // Ligatures still expand to letters.
        assert_eq!(
            lay_out(&[&[("\u{FB01}", 0.0, 5.0), ("t", 5.0, 3.0)]]),
            "fit"
        );
    }

    #[test]
    fn a_line_break_drops_the_spaces_around_it_and_roll_back_restores_a_mark() {
        let mut layout = TextLayout::default();
        layout.begin_string();
        layout.push(" ", (0.0, 700.0), ends_at(2.5, 700.0, 10.0));
        layout.push("a", (2.5, 700.0), ends_at(7.5, 700.0, 10.0));
        layout.push(" ", (7.5, 700.0), ends_at(10.0, 700.0, 10.0));
        let mark = layout.mark();
        layout.begin_string();
        layout.push("b", (0.0, 686.0), ends_at(5.0, 686.0, 10.0));
        assert_eq!(layout.out, "a\nb");
        layout.roll_back(mark);
        layout.begin_string();
        layout.push("c", (7.6, 700.0), ends_at(12.6, 700.0, 10.0));
        assert_eq!(layout.out, "a c");
    }

    #[test]
    fn a_stream_truncated_mid_operand_salvages_every_complete_show_before_it() {
        // A real "the stream was cut off" shape: two complete `Tj`
        // shows, then a third string literal that never closes because
        // the underlying bytes simply ran out - the same thing a
        // salvaged, partially-decoded FlateDecode stream looks like.
        // The whole page must not be lost over the one incomplete tail.
        assert_eq!(
            show_text(b"BT (First) Tj (Second) Tj (Third but cut off"),
            vec!["First", "Second"]
        );
    }

    #[test]
    fn a_malformed_operand_with_more_real_content_after_it_still_errors() {
        // A stray `)` at an operand position is a hard, immediate
        // "unexpected byte" - not an exhaustion at all, since the
        // lexer's own position sits well before end of input, with
        // real, well-formed content still following it. The operand
        // grammar's own hard-error guarantee (see this function's own
        // doc comment) must still hold for a genuinely malformed token
        // in the middle of the stream, distinct from the stream simply
        // running out of bytes.
        assert!(content_spans(b"BT (First) Tj ) (Second) Tj ET").is_err());
    }

    #[test]
    fn marked_content_operators_carry_their_property_lists() {
        let spans = content_spans(
            b"/Span <</ActualText (fi)>> BDC (a) Tj EMC /OC /MC0 BDC /Artifact BMC EMC EMC \
                  /X 5 BDC EMC",
        )
        .unwrap();
        let kinds: Vec<String> = spans
            .iter()
            .map(|s| match s {
                CSpan::BeginMarked(None) => "begin".to_string(),
                CSpan::BeginMarked(Some(PdfObj::Dict(d))) => {
                    format!("begin {:?}", d.get(b"ActualText".as_slice()))
                }
                CSpan::BeginMarked(Some(PdfObj::Name(n))) => {
                    format!("begin /{}", String::from_utf8_lossy(n))
                }
                CSpan::EndMarked => "end".to_string(),
                CSpan::Show { .. } => "show".to_string(),
                _ => "other".to_string(),
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "begin Some(Str([102, 105]))",
                "show",
                "end",
                "begin /MC0",
                "begin",
                "end",
                "end",
                // A property list that's neither a dictionary nor a
                // name still opens a sequence, so its `EMC` pairs up.
                "begin",
                "end",
            ]
        );
    }

    #[test]
    fn text_strings_decode_by_their_byte_order_mark() {
        // UTF-16BE, with a surrogate pair and an unpaired surrogate.
        assert_eq!(decode_text_string(b"\xFE\xFF\x00f\x00i"), "fi");
        assert_eq!(
            decode_text_string(b"\xFE\xFF\xD8\x35\xDC\x00\xD8\x00\x00a"),
            "\u{1D400}\u{FFFD}a"
        );
        assert_eq!(decode_text_string(b"\xFE\xFF\x00a\x00"), "a");
        assert_eq!(decode_text_string(b"\xFE\xFF"), "");
        // UTF-16LE and UTF-8 marks.
        assert_eq!(decode_text_string(b"\xFF\xFEf\x00i\x00"), "fi");
        assert_eq!(decode_text_string(b"\xEF\xBB\xBFcaf\xC3\xA9"), "café");
        // A language escape is dropped, through the end when unclosed.
        assert_eq!(
            decode_text_string(b"\xFE\xFF\x00\x1Bja\x00\x1B\x30\x42"),
            "\u{3042}"
        );
        assert_eq!(decode_text_string(b"\xFE\xFF\x00a\x00\x1Ben"), "a");
    }

    #[test]
    fn pdfdoc_encoding_follows_annex_d() {
        // Expected values from pdfminer.six's own PDFDocEncoding table,
        // which marks the three undefined codes U+0000 (U+FFFD here).
        assert_eq!(decode_text_string(b"(fi) caf\xE9"), "(fi) café");
        assert_eq!(
            decode_text_string(b"\x18\x1B\x1F"),
            "\u{02D8}\u{02D9}\u{02DC}"
        );
        assert_eq!(
            decode_text_string(b"\x80\x8A\x93\x9E\xA0"),
            "\u{2022}\u{2212}\u{FB01}\u{017E}\u{20AC}"
        );
        assert_eq!(
            decode_text_string(b"\x7F\x9F\xAD"),
            "\u{FFFD}\u{FFFD}\u{FFFD}"
        );
    }

    #[test]
    fn actual_text_drops_control_and_zero_width_characters() {
        assert_eq!(clean_actual_text("\t\u{3}"), "\t");
        assert_eq!(clean_actual_text("\u{7}"), "");
        assert_eq!(clean_actual_text("\u{200B}\u{FEFF}"), "");
        // Text, whitespace, and a soft hyphen all stay.
        assert_eq!(
            clean_actual_text("in\u{AD}\u{2002}x\r\n"),
            "in\u{AD}\u{2002}x\r\n"
        );
    }

    #[test]
    fn actual_text_holding_u_fffd_is_no_actual_text() {
        // A real tab leader's shape: U+0008, then a U+FFFD per dot.
        assert_eq!(
            actual_text_from_bytes(b"\xFE\xFF\x00\x08\xFF\xFD\xFF\xFD"),
            None
        );
        // So is text that only decodes to U+FFFD (a lone surrogate).
        assert_eq!(actual_text_from_bytes(b"\xFE\xFF\x00a\xD8\x00"), None);
        // Cleaned-to-empty ActualText is still ActualText: the content
        // it covers has no text.
        assert_eq!(
            actual_text_from_bytes(b"\xFE\xFF\x00\x07"),
            Some(String::new())
        );
        assert_eq!(
            actual_text_from_bytes(b"\xFE\xFF\x00f\x00i"),
            Some("fi".to_string())
        );
    }

    /// One shown string's glyphs, as `(text, x, width)`, and the
    /// ActualText covering it, if any.
    type ReplacedString<'a> = (Option<&'a str>, &'a [(&'a str, f64, f64)]);

    /// `lay_out`, with ActualText: a string paired with `Some(text)` is
    /// covered by that replacement.
    fn lay_out_replaced(strings: &[ReplacedString]) -> String {
        let mut layout = TextLayout::default();
        for (replacement, glyphs) in strings {
            if let Some(text) = replacement {
                layout.begin_replacement(text.to_string());
            }
            layout.begin_string();
            for &(text, x, w) in *glyphs {
                layout.push(text, (x, 700.0), ends_at(x + w, 700.0, 10.0));
            }
            if replacement.is_some() {
                layout.end_replacement();
            }
        }
        layout.out
    }

    #[test]
    fn actual_text_stands_in_for_the_glyphs_it_covers() {
        // Chrome's print-to-PDF: a ligature glyph whose own text is
        // U+0000, covered by ActualText "fi".
        assert_eq!(
            lay_out_replaced(&[
                (None, &[("d", 0.0, 5.0), ("e", 5.0, 5.0)]),
                (Some("fi"), &[("\0", 10.0, 5.0)]),
                (None, &[("n", 15.0, 5.0), ("e", 20.0, 5.0)]),
            ]),
            "define"
        );
        // Two glyphs covered: the text after is measured from where the
        // second ends (18), not the first (15, a 0.3 em gap).
        assert_eq!(
            lay_out_replaced(&[
                (None, &[("d", 0.0, 5.0), ("e", 5.0, 5.0)]),
                (Some("fi"), &[("f", 10.0, 5.0), ("i", 15.0, 3.0)]),
                (None, &[("n", 18.0, 5.0)]),
            ]),
            "defin"
        );
        // Text that's empty once cleaned hides what it covers.
        assert_eq!(
            lay_out_replaced(&[
                (None, &[("a", 0.0, 5.0)]),
                (Some(""), &[("x", 5.0, 0.5)]),
                (None, &[("b", 5.5, 5.0)]),
            ]),
            "ab"
        );
    }

    #[test]
    fn whitespace_in_actual_text_always_breaks_the_word() {
        // A tab's ActualText between words that touch: the producer
        // said there's a break, and it's written as the tab.
        assert_eq!(
            lay_out_replaced(&[
                (None, &[("a", 0.0, 5.0)]),
                (Some("\t"), &[(" ", 5.0, 0.1)]),
                (None, &[("b", 5.1, 5.0)]),
            ]),
            "a\tb"
        );
        // Leading whitespace in visible ActualText is its separator: a
        // contents line's leader dots and page number.
        assert_eq!(
            lay_out_replaced(&[
                (None, &[("Intro", 0.0, 25.0)]),
                (
                    Some("\t3"),
                    &[(".", 25.0, 3.0), (".", 28.0, 3.0), ("3", 31.0, 5.0)]
                ),
            ]),
            "Intro\t3"
        );
    }

    #[test]
    fn a_replacement_is_written_once_and_rolls_back_with_its_mark() {
        let mut layout = TextLayout::default();
        layout.begin_replacement("fi".to_string());
        let mark = layout.mark();
        for x in [0.0, 5.0] {
            layout.begin_string();
            layout.push("\0", (x, 700.0), ends_at(x + 5.0, 700.0, 10.0));
        }
        assert_eq!(layout.out, "fi");
        // A Form that failed after writing it: rolled back, the
        // replacement waits for its first glyph again.
        layout.roll_back(mark);
        assert_eq!(layout.out, "");
        layout.begin_string();
        layout.push("\0", (0.0, 700.0), ends_at(5.0, 700.0, 10.0));
        layout.end_replacement();
        layout.begin_string();
        layout.push("x", (5.0, 700.0), ends_at(10.0, 700.0, 10.0));
        assert_eq!(layout.out, "fix");
    }

    #[test]
    fn a_space_glyph_decoding_to_a_newline_breaks_the_word_not_the_line() {
        assert_eq!(
            lay_out(&[&[("a", 0.0, 5.0), ("\n", 5.0, 2.5), ("b", 7.5, 5.0)]]),
            "a b"
        );
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    fn tpath() -> &'static Path {
        Path::new("test")
    }

    #[test]
    fn lzw_decode_matches_the_specs_worked_example_and_salvages_a_cut_stream() {
        // ISO 32000-1 7.4.4.2's example: 45 45 45 45 45 65 45 45 45 66.
        let encoded = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        let plain = [45u8, 45, 45, 45, 45, 65, 45, 45, 45, 66];
        assert_eq!(
            PdfReader::lzw_decode(&encoded, None, tpath()).unwrap(),
            plain
        );
        // Without the end-of-data code the decode simply ends with the input.
        assert_eq!(
            PdfReader::lzw_decode(&encoded[..8], None, tpath()).unwrap()[..9],
            plain[..9]
        );
        // A first code that isn't a literal can't start a stream; a code past
        // the table breaks it, keeping what came before.
        assert!(PdfReader::lzw_decode(&[0xFF, 0xFF, 0x80], None, tpath()).is_err());
        let mut broken = encoded[..4].to_vec();
        broken.extend_from_slice(&[0xFF, 0xFF]);
        assert!(
            !PdfReader::lzw_decode(&broken, None, tpath())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn flate_decode_salvages_a_stream_truncated_before_the_trailer() {
        // Same "Hello, PDF!" bytes as the round-trip test above, cut at
        // several real points before the 4-byte Adler-32 trailer -
        // exactly the shape a real, interrupted write/download leaves
        // behind. Values confirmed by direct inspection before being
        // hardcoded, not assumed from the DEFLATE grammar alone.
        let framed: &[u8] = &[
            120, 156, 243, 72, 205, 201, 201, 215, 81, 8, 112, 113, 83, 4, 0, 21, 171, 3, 60,
        ];
        // Cut mid-block, before any literal has fully decoded yet -
        // nothing to salvage, so this still correctly hard-errors
        // rather than silently returning empty content.
        assert!(PdfReader::flate_decode(&framed[..3], None, tpath()).is_err());
        assert!(PdfReader::flate_decode(&framed[..4], None, tpath()).is_err());
        assert!(PdfReader::flate_decode(&framed[..5], None, tpath()).is_err());
        // Cut after some literals have already decoded - salvage the
        // real prefix instead of losing it.
        assert_eq!(
            PdfReader::flate_decode(&framed[..6], None, tpath()).unwrap(),
            b"Hel"
        );
        assert_eq!(
            PdfReader::flate_decode(&framed[..9], None, tpath()).unwrap(),
            b"Hello,"
        );
        // Cut right after the body finishes but before the trailer -
        // the content is already fully, validly decoded; there's
        // simply nothing left to check it against, so it's trusted
        // rather than discarded over a missing checksum.
        assert_eq!(
            PdfReader::flate_decode(&framed[..15], None, tpath()).unwrap(),
            b"Hello, PDF!"
        );
    }

    #[test]
    fn flate_round_trips_a_zlib_stream_and_rejects_a_bad_checksum() {
        // Bytes produced once by CPython's own zlib.compress (not
        // hand-assembled): `Hello, PDF!` framed per RFC 1950.
        let framed: &[u8] = &[
            120, 156, 243, 72, 205, 201, 201, 215, 81, 8, 112, 113, 83, 4, 0, 21, 171, 3, 60,
        ];
        assert_eq!(
            PdfReader::flate_decode(framed, None, tpath()).unwrap(),
            b"Hello, PDF!"
        );
        // Same bytes with a corrupted Adler-32 trailer must fail, not
        // silently decode.
        let mut bad = framed.to_vec();
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        assert!(PdfReader::flate_decode(&bad, None, tpath()).is_err());
        // Raw DEFLATE with no zlib framing decodes too (lenient real
        // writers), via the identical `inflate` both paths share.
        assert_eq!(
            PdfReader::flate_decode(&framed[2..framed.len() - 4], None, tpath()).unwrap(),
            b"Hello, PDF!"
        );
    }

    #[test]
    fn ascii85_decodes_adobe_variant_vectors() {
        // Encoded once by CPython's own base64.a85encode (raw, no
        // `<~` framing): `Hello world`.
        let encoded = b"87cURD]j7BEbo7";
        assert_eq!(
            PdfReader::ascii85_decode(encoded, tpath()).unwrap(),
            b"Hello world"
        );
        // `z` is four zero bytes; a lone trailing character is
        // malformed, not silently dropped.
        assert_eq!(
            PdfReader::ascii85_decode(b"z", tpath()).unwrap(),
            &[0, 0, 0, 0]
        );
        // An 11-character tail is a lone final character (k == 1),
        // malformed rather than silently dropped (`87cURD]j7BE` =
        // 5 + 5 + 1); trailing whitespace is fine.
        assert!(PdfReader::ascii85_decode(b"87cURD]j7BE", tpath()).is_err());
        assert!(PdfReader::ascii85_decode(b"87cURD]j7BEbo7 ", tpath()).is_ok());
    }

    #[test]
    fn ascii_hex_ignores_whitespace_and_pads_odd_nibbles() {
        // Payload only (no `<` opener - stream data never includes
        // delimiters); the `>` terminator is required.
        assert_eq!(
            PdfReader::ascii_hex_decode(b"48656c6c6f>", tpath()).unwrap(),
            b"Hello"
        );
        assert_eq!(
            PdfReader::ascii_hex_decode(b"48 65 6c\n6c 6f>", tpath()).unwrap(),
            b"Hello"
        );
        assert_eq!(PdfReader::ascii_hex_decode(b"4>", tpath()).unwrap(), b"@");
        assert!(PdfReader::ascii_hex_decode(b"48", tpath()).is_err());
        assert!(PdfReader::ascii_hex_decode(b"zz>", tpath()).is_err());
    }

    #[test]
    fn run_length_handles_literal_repeat_and_end() {
        // Hand-computed: 3 literals, 3 repeats of `x`, end.
        assert_eq!(
            PdfReader::run_length_decode(&[0x02, b'A', b'B', b'C', 0xFE, b'x', 0x80], tpath())
                .unwrap(),
            b"ABCxxx"
        );
        assert!(PdfReader::run_length_decode(&[0x05, b'A'], tpath()).is_err());
    }

    #[test]
    fn png_predictor_reconstructs_sub_rows() {
        // Hand-computed, Columns 2 × Colors 1: row [1, 10, 20] means
        // Sub filter with deltas 10, 20 -> values 10, 30.
        let data = [1u8, 10, 20, 1, 30, 40];
        assert_eq!(
            PdfReader::apply_predictor(&data, 10, Some(2), Some(1), Some(8), tpath()).unwrap(),
            vec![10, 30, 30, 70]
        );
        // Predictor 1 is a pass-through; unknown predictors and ragged
        // rows are clean errors.
        assert_eq!(
            PdfReader::apply_predictor(&data, 1, None, None, None, tpath()).unwrap(),
            data.to_vec()
        );
        assert!(PdfReader::apply_predictor(&data, 99, None, None, None, tpath()).is_err());
        assert!(
            PdfReader::apply_predictor(&[1, 10], 10, Some(2), Some(1), Some(8), tpath()).is_err()
        );
    }

    #[test]
    fn xref_table_parses_subsections_and_trailer() {
        let bytes = b"xref\n0 2\n0000000000 65535 f\r\n0000000017 00000 n\r\ntrailer\n<< /Size 2 /Root 1 0 R >>";
        let mut lexer = PdfLexer::new(bytes);
        // Skip the `xref` keyword the caller consumes in production.
        lexer.expect(b"xref").unwrap();
        let mut xref = BTreeMap::new();
        assert!(PdfReader::parse_xref_subsections(&mut lexer, &mut xref, 9999).unwrap());
        assert_eq!(xref.get(&0), Some(&XrefEntry::Free));
        assert_eq!(xref.get(&1), Some(&XrefEntry::Offset(17)));
        lexer.skip_ws();
        lexer.expect(b"trailer").unwrap();
        let PdfObj::Dict(trailer) = lexer.parse_object(0).unwrap() else {
            panic!("trailer must parse as a dictionary");
        };
        assert_eq!(trailer.get(b"Size".as_slice()), Some(&PdfObj::Int(2)));
    }

    #[test]
    fn xref_stream_decodes_all_three_entry_types() {
        // Hand-built: W[1 4 2], Size 3, no /Index (whole run).
        // Entry 0: type 0 (free). Entry 1: type 1, offset 10.
        // Entry 2: type 2, objstm 1, index 5.
        let data = [
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
            0x01, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, //
            0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x05, //
        ];
        let mut map = BTreeMap::new();
        map.insert(
            b"W".to_vec(),
            PdfObj::Array(vec![PdfObj::Int(1), PdfObj::Int(4), PdfObj::Int(2)]),
        );
        map.insert(b"Size".to_vec(), PdfObj::Int(3));
        let (file, scratch) = tempfile_for_test(b"");
        let mut reader = PdfReader {
            file,
            file_len: 64,
            xref: BTreeMap::new(),
            trailer: BTreeMap::new(),
            objstm_cache: HashMap::new(),
            encryption: None,
            text_stats: PdfTextStats::default(),
        };
        reader.read_xref_stream(&map, &data, tpath()).unwrap();
        assert_eq!(reader.xref.get(&0), Some(&XrefEntry::Free));
        assert_eq!(reader.xref.get(&1), Some(&XrefEntry::Offset(10)));
        assert_eq!(
            reader.xref.get(&2),
            Some(&XrefEntry::Compressed {
                objstm: 1,
                index: 5
            })
        );
        drop(reader);
        std::fs::remove_file(&scratch).unwrap();
    }

    /// A throwaway empty file handle for tests that never touch disk -
    /// xref-stream decoding is pure in-memory work, but the reader
    /// owns its `File`, so one has to exist. Returns the path too so
    /// the test can remove it after dropping the reader (Windows
    /// refuses to delete an open file, so the drop-then-remove order
    /// matters there).
    fn tempfile_for_test(seed: &[u8]) -> (fs::File, std::path::PathBuf) {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "sniff-rs-test-{}.tmp",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&path, seed).unwrap();
        (fs::File::open(&path).unwrap(), path)
    }
}

#[cfg(test)]
mod encryption_tests {
    use super::*;

    // Every expected value below is a real Standard Security
    // Handler `/Encrypt` dictionary lifted byte-for-byte from a real
    // encrypted PDF (a genuine CTP insurance receipt, R3/RC4/128-bit,
    // an empty user password) and independently cross-checked
    // against both `pikepdf`'s own exposed `encryption_key` and a
    // from-scratch Python re-implementation of Algorithm 2/5 (using
    // `hashlib.md5`/PyCryptodome's `ARC4`) before being hardcoded
    // here - not derived from this project's own code and assumed
    // correct.
    const REAL_O: [u8; 32] = [
        0xb0, 0x1a, 0x9b, 0x28, 0x08, 0x86, 0x18, 0xb4, 0x84, 0x9d, 0x1e, 0x1f, 0xac, 0xf1, 0xa3,
        0x8a, 0xb3, 0x4b, 0x2c, 0x52, 0xd9, 0xc8, 0xfc, 0x8d, 0x7f, 0x13, 0x66, 0x01, 0x6e, 0xcf,
        0xa3, 0xa0,
    ];
    const REAL_ID0: [u8; 16] = [
        0xf4, 0x54, 0xcd, 0x91, 0x2a, 0x26, 0xe6, 0xff, 0x19, 0x93, 0xb9, 0x5a, 0xc2, 0xb5, 0xa3,
        0xaf,
    ];
    const REAL_FILE_KEY: [u8; 16] = [
        0x6f, 0x7f, 0x1b, 0x54, 0x89, 0x07, 0x00, 0x45, 0xeb, 0x16, 0x6e, 0x8f, 0x3a, 0x80, 0xc2,
        0x43,
    ];
    const REAL_U_PREFIX: [u8; 16] = [
        0x1c, 0x2a, 0xb5, 0xc7, 0xc9, 0xce, 0x95, 0x62, 0xe9, 0x7c, 0x6f, 0x98, 0xd2, 0x27, 0xb2,
        0xb1,
    ];

    #[test]
    fn compute_file_key_matches_a_real_encrypted_pdf() {
        let key = pdf_compute_file_key(&REAL_O, -1852, &REAL_ID0, 3, 16, true);
        assert_eq!(key, REAL_FILE_KEY);
    }

    #[test]
    fn compute_u_r34_matches_the_same_real_pdfs_stored_u_prefix() {
        let u = pdf_compute_u_r34(&REAL_FILE_KEY, &REAL_ID0);
        assert_eq!(u, REAL_U_PREFIX);
    }

    #[test]
    fn object_key_and_decrypt_round_trip_rc4() {
        let enc = PdfEncryption {
            file_key: REAL_FILE_KEY.to_vec(),
            cipher: PdfCipher::Rc4,
        };
        let plaintext = b"real object content";
        let key = enc.object_key(7, 0);
        let ciphertext = pdf_crypto::rc4(&key, plaintext);
        assert_eq!(enc.decrypt(7, 0, &ciphertext).unwrap(), plaintext);
        // A different object number must derive a different key -
        // otherwise every object in the file would share one RC4
        // keystream, a real, catastrophic weakness Algorithm 1 exists
        // specifically to avoid.
        assert_ne!(enc.object_key(7, 0), enc.object_key(8, 0));
    }

    #[test]
    fn a_non_empty_user_password_fails_the_u_check() {
        // The real file's own key only reproduces its own stored /U -
        // a wrong key (as if a real, non-empty user password had been
        // used) must not coincidentally validate.
        let wrong_key = [0u8; 16];
        let computed = pdf_compute_u_r34(&wrong_key, &REAL_ID0);
        assert_ne!(computed, REAL_U_PREFIX);
    }

    // Every value below is real `/U`/`/UE` bytes lifted from two
    // real, `pikepdf`-encrypted PDFs (empty user password, /V 5 -
    // one /R 6, one the deprecated /R 5), cross-checked against a
    // from-scratch Python re-implementation of ISO 32000-2's own
    // Algorithm 2.A/2.B (`hashlib.sha256/384/512` + PyCryptodome's
    // AES) and against `pikepdf`'s own exposed `encryption_key`
    // before being hardcoded here.
    const R6_U: [u8; 48] = [
        0x7c, 0xe9, 0xbb, 0x2f, 0xd9, 0x68, 0x88, 0x66, 0x45, 0x7d, 0x9f, 0x5a, 0x58, 0xc9, 0x56,
        0x88, 0x91, 0xd9, 0x33, 0x11, 0x12, 0xf3, 0x1b, 0xd9, 0xea, 0xec, 0x39, 0x0e, 0xbc, 0x25,
        0x88, 0x05, 0xcb, 0x1d, 0x13, 0x03, 0xb0, 0x99, 0xb0, 0x83, 0x99, 0x68, 0x2d, 0x9f, 0x52,
        0x3a, 0xe9, 0x8f,
    ];
    const R6_UE: [u8; 32] = [
        0x44, 0xbb, 0x1b, 0x30, 0xbd, 0x13, 0x57, 0x1c, 0xfa, 0x3d, 0x6a, 0xf9, 0x15, 0xdd, 0x24,
        0x63, 0xb7, 0x08, 0xc5, 0xa6, 0x75, 0xcf, 0x26, 0x73, 0x3f, 0xe7, 0x95, 0x6a, 0xc6, 0x58,
        0x3d, 0x31,
    ];
    const R6_FILE_KEY: [u8; 32] = [
        0x41, 0x14, 0x10, 0x84, 0x7a, 0xc0, 0xf4, 0x22, 0x68, 0x81, 0xdb, 0x89, 0x29, 0xc6, 0xa5,
        0x91, 0xdf, 0x9e, 0xc1, 0xd8, 0x25, 0x33, 0xb2, 0xbd, 0xc4, 0x46, 0xb2, 0x52, 0x0a, 0x04,
        0xaf, 0x89,
    ];
    const R5_U: [u8; 48] = [
        0x2e, 0x77, 0xec, 0x57, 0xfa, 0x49, 0x4d, 0xb8, 0x94, 0x70, 0x8a, 0x7d, 0xea, 0xac, 0xbc,
        0x15, 0x49, 0x03, 0xe7, 0xb0, 0x4d, 0x61, 0xfa, 0x2b, 0x2f, 0xf8, 0xa9, 0xf9, 0x73, 0x85,
        0x6c, 0x68, 0x60, 0xd0, 0x28, 0x90, 0x94, 0x99, 0x78, 0x60, 0x3e, 0x43, 0x32, 0x1d, 0xc2,
        0x5c, 0x19, 0xe5,
    ];
    const R5_UE: [u8; 32] = [
        0xc9, 0x89, 0x8c, 0x51, 0x07, 0xed, 0x8e, 0x85, 0xc6, 0x68, 0x0a, 0x97, 0x40, 0x53, 0x4b,
        0x47, 0xe5, 0xc6, 0x02, 0xf5, 0x4d, 0x71, 0x70, 0x1b, 0x3d, 0x8e, 0x36, 0x4a, 0x19, 0x83,
        0x27, 0x09,
    ];
    const R5_FILE_KEY: [u8; 32] = [
        0x3d, 0x14, 0x0e, 0x9e, 0x6d, 0x63, 0xff, 0xff, 0x93, 0xeb, 0xdf, 0xb3, 0x37, 0xd4, 0xe8,
        0x7f, 0xfc, 0x32, 0x6d, 0xc9, 0x15, 0xb8, 0x34, 0xac, 0x47, 0xf9, 0xa6, 0x1d, 0x7d, 0xba,
        0x56, 0xb5,
    ];

    fn recover_v5_file_key(u: &[u8; 48], ue: &[u8; 32], revision: i64) -> Vec<u8> {
        let validation_salt = &u[32..40];
        let key_salt = &u[40..48];
        let check = pdf_crypto::hardened_hash(b"", validation_salt, b"", revision);
        assert_eq!(
            &check[..],
            &u[0..32],
            "validation hash must match /U's own prefix"
        );
        let intermediate_key = pdf_crypto::hardened_hash(b"", key_salt, b"", revision);
        pdf_crypto::aes_cbc_decrypt_no_padding(&intermediate_key, &[0u8; 16], ue)
    }

    #[test]
    fn hardened_hash_recovers_the_real_r6_file_key() {
        assert_eq!(recover_v5_file_key(&R6_U, &R6_UE, 6), R6_FILE_KEY);
    }

    #[test]
    fn single_round_sha256_recovers_the_real_r5_file_key() {
        // /R 5's own key derivation is exactly `hardened_hash` with
        // its 64-round mixing loop skipped entirely - a single
        // SHA-256 round - confirmed by using the identical function
        // with `revision = 5` and getting the real, independently-
        // verified R5 key back.
        assert_eq!(recover_v5_file_key(&R5_U, &R5_UE, 5), R5_FILE_KEY);
    }

    #[test]
    fn v5_setup_rejects_a_tampered_validation_salt() {
        // A wrong salt (standing in for a real, non-empty user
        // password's own different digest) must not coincidentally
        // reproduce /U's own stored hash.
        let mut tampered = R6_U;
        tampered[32] ^= 0xFF;
        let bad_check = pdf_crypto::hardened_hash(b"", &tampered[32..40], b"", 6);
        assert_ne!(bad_check[..], R6_U[0..32]);
    }
}
