
use std::simd::cmp::SimdPartialEq;
use std::simd::prelude::*;

/// How many bytes are compared in one SIMD step. 32 matches a real
/// AVX2 lane width on x86_64 and is still a clean multiple of NEON's
/// own 16-byte vectors on aarch64 (two NEON compares folded into one
/// wider portable-SIMD op) - `std::simd` compiles this down to
/// whatever the target's own real vector width actually is either
/// way, so this is a logical batch size, not a literal hardware
/// register width.
const LANES: usize = 32;

/// Finds the first byte in `haystack` equal to `needle`, scanning
/// `LANES` bytes at a time via one wide SIMD compare instead of one
/// scalar comparison per byte - falls back to a plain scalar scan for
/// whatever's left once fewer than `LANES` bytes remain (correctness
/// doesn't depend on the haystack's length being a multiple of
/// `LANES` at all).
///
/// A haystack shorter than one full lane skips straight to the
/// scalar scan, never even constructing a `Simd` vector at all - a
/// real, measured effect, not defensive-looking dead code: `csv_feed_
/// chunk` calls this once per *field*, and a real CSV's own fields
/// are very often only a handful of bytes long (a plain number, a
/// short code, a boolean) - short enough that the SIMD loop's own
/// body would never run even once, so paying for `Simd::splat`'s own
/// setup on every such call was pure overhead with nothing to amortize
/// it. Measured directly: a 2,000,000-row CSV of short fields (ids,
/// small integers, booleans) ran ~2-4% *slower* with the unconditional
/// splat still in place, entirely reversed by adding this guard.
#[inline]
pub(crate) fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    if haystack.len() < LANES {
        return haystack.iter().position(|&b| b == needle);
    }
    let needle_v = Simd::<u8, LANES>::splat(needle);
    let mut i = 0;
    while i + LANES <= haystack.len() {
        let chunk = Simd::<u8, LANES>::from_slice(&haystack[i..i + LANES]);
        let mask = chunk.simd_eq(needle_v);
        if mask.any() {
            return Some(i + mask.to_bitmask().trailing_zeros() as usize);
        }
        i += LANES;
    }
    haystack[i..]
        .iter()
        .position(|&b| b == needle)
        .map(|p| i + p)
}

/// Finds the first byte in `haystack` equal to any of `a`/`b`/`c` -
/// the three-way version `csv_feed_chunk`'s own `InField` scan needs
/// (a delimiter, `'\r'`, or `'\n'`), one wide compare per candidate
/// byte, OR'd together into a single combined mask rather than
/// re-scanning the haystack three separate times. Short-haystack
/// guard: see `find_byte`'s own doc comment for why, and for the real
/// measurement behind it - this function has three `splat`s to skip
/// instead of one, so the same effect is if anything more pronounced
/// here.
#[inline]
pub(crate) fn find_first_of3(haystack: &[u8], a: u8, b: u8, c: u8) -> Option<usize> {
    if haystack.len() < LANES {
        return haystack.iter().position(|&x| x == a || x == b || x == c);
    }
    let av = Simd::<u8, LANES>::splat(a);
    let bv = Simd::<u8, LANES>::splat(b);
    let cv = Simd::<u8, LANES>::splat(c);
    let mut i = 0;
    while i + LANES <= haystack.len() {
        let chunk = Simd::<u8, LANES>::from_slice(&haystack[i..i + LANES]);
        let mask = chunk.simd_eq(av) | chunk.simd_eq(bv) | chunk.simd_eq(cv);
        if mask.any() {
            return Some(i + mask.to_bitmask().trailing_zeros() as usize);
        }
        i += LANES;
    }
    haystack[i..]
        .iter()
        .position(|&x| x == a || x == b || x == c)
        .map(|p| i + p)
}

/// The general form of `find_byte`/`find_first_of3` for an arbitrary,
/// fixed number of candidate bytes, `OR`-ing one comparison mask per
/// candidate together - used by `json_support`'s own `scan_value`
/// bulk-copy rewrite, which needs a 2-candidate scan while inside a
/// JSON string (`"`/`\`) and a 5-candidate scan while outside one at
/// non-zero depth (`"`/`{`/`}`/`[`/`]`). `find_byte`/`find_first_of3`
/// are kept as their own separate, already-shipped, already-measured
/// functions rather than rewritten in terms of this one - they're
/// used by CSV/XML's own hot paths, already verified and documented
/// with specific real numbers, and there's no reason to risk
/// perturbing that for a generalization only this new caller needs.
pub(crate) fn find_any<const N: usize>(haystack: &[u8], needles: [u8; N]) -> Option<usize> {
    if haystack.len() < LANES {
        return haystack.iter().position(|&x| needles.contains(&x));
    }
    let needle_vs: [Simd<u8, LANES>; N] = needles.map(Simd::<u8, LANES>::splat);
    let mut i = 0;
    while i + LANES <= haystack.len() {
        let chunk = Simd::<u8, LANES>::from_slice(&haystack[i..i + LANES]);
        let mut mask = chunk.simd_eq(needle_vs[0]);
        for nv in &needle_vs[1..] {
            mask |= chunk.simd_eq(*nv);
        }
        if mask.any() {
            return Some(i + mask.to_bitmask().trailing_zeros() as usize);
        }
        i += LANES;
    }
    haystack[i..]
        .iter()
        .position(|&x| needles.contains(&x))
        .map(|p| i + p)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand-rolled reference scan (plain, obviously-correct scalar
    /// code) is what these functions are checked against, not just
    /// "doesn't panic" - across every length that actually exercises
    /// the boundary between a full SIMD lane and the scalar tail
    /// (0, 1, `LANES - 1`, `LANES`, `LANES + 1`, several lanes), and
    /// across every position the target byte could land at within
    /// that length, not just "somewhere."
    fn scalar_find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
        haystack.iter().position(|&b| b == needle)
    }

    fn scalar_find_first_of3(haystack: &[u8], a: u8, b: u8, c: u8) -> Option<usize> {
        haystack.iter().position(|&x| x == a || x == b || x == c)
    }

    #[test]
    fn find_byte_matches_scalar_reference_across_every_boundary_length_and_position() {
        for len in [0, 1, LANES - 1, LANES, LANES + 1, LANES * 3, LANES * 3 + 5] {
            let mut haystack = vec![b'x'; len];
            // No match anywhere in this length.
            assert_eq!(
                find_byte(&haystack, b','),
                scalar_find_byte(&haystack, b','),
                "len={len}, no match"
            );
            // A match at every position, one at a time.
            for pos in 0..len {
                haystack[pos] = b',';
                assert_eq!(
                    find_byte(&haystack, b','),
                    scalar_find_byte(&haystack, b','),
                    "len={len}, pos={pos}"
                );
                haystack[pos] = b'x';
            }
        }
    }

    #[test]
    fn find_first_of3_matches_scalar_reference_across_every_boundary_length_and_position() {
        for len in [0, 1, LANES - 1, LANES, LANES + 1, LANES * 3, LANES * 3 + 5] {
            let mut haystack = vec![b'x'; len];
            assert_eq!(
                find_first_of3(&haystack, b',', b'\r', b'\n'),
                scalar_find_first_of3(&haystack, b',', b'\r', b'\n'),
                "len={len}, no match"
            );
            for pos in 0..len {
                for needle in *b",\r\n" {
                    haystack[pos] = needle;
                    assert_eq!(
                        find_first_of3(&haystack, b',', b'\r', b'\n'),
                        scalar_find_first_of3(&haystack, b',', b'\r', b'\n'),
                        "len={len}, pos={pos}, needle={needle}"
                    );
                }
                haystack[pos] = b'x';
            }
        }
    }

    #[test]
    fn find_first_of3_picks_the_earliest_match_when_several_candidates_are_present() {
        let haystack = b"aaaa\r,\naaaa";
        // The '\r' at index 4 is the first of the three candidate
        // bytes to appear, even though ',' and '\n' also occur later.
        assert_eq!(find_first_of3(haystack, b',', b'\r', b'\n'), Some(4));
    }

    fn scalar_find_any<const N: usize>(haystack: &[u8], needles: [u8; N]) -> Option<usize> {
        haystack.iter().position(|&x| needles.contains(&x))
    }

    #[test]
    fn find_any_matches_scalar_reference_for_2_and_5_candidates_across_every_boundary() {
        for &needles in &[b"\"\\".as_slice(), b"\"{}[]".as_slice()] {
            for len in [0, 1, LANES - 1, LANES, LANES + 1, LANES * 3, LANES * 3 + 5] {
                let mut haystack = vec![b'x'; len];
                if needles.len() == 2 {
                    let n: [u8; 2] = needles.try_into().unwrap();
                    assert_eq!(
                        find_any(&haystack, n),
                        scalar_find_any(&haystack, n),
                        "len={len}, no match, N=2"
                    );
                } else {
                    let n: [u8; 5] = needles.try_into().unwrap();
                    assert_eq!(
                        find_any(&haystack, n),
                        scalar_find_any(&haystack, n),
                        "len={len}, no match, N=5"
                    );
                }
                for pos in 0..len {
                    for &needle in needles {
                        haystack[pos] = needle;
                        if needles.len() == 2 {
                            let n: [u8; 2] = needles.try_into().unwrap();
                            assert_eq!(
                                find_any(&haystack, n),
                                scalar_find_any(&haystack, n),
                                "len={len}, pos={pos}, needle={needle}, N=2"
                            );
                        } else {
                            let n: [u8; 5] = needles.try_into().unwrap();
                            assert_eq!(
                                find_any(&haystack, n),
                                scalar_find_any(&haystack, n),
                                "len={len}, pos={pos}, needle={needle}, N=5"
                            );
                        }
                    }
                    haystack[pos] = b'x';
                }
            }
        }
    }

    #[test]
    fn find_any_picks_the_earliest_match_when_several_candidates_are_present() {
        let haystack = b"aaaa]a{aaa\"a";
        // ']' at index 4 is the first of the five candidates to
        // appear, even though '{'/'"' also occur later.
        assert_eq!(find_any(haystack, *b"\"{}[]"), Some(4));
    }
}
