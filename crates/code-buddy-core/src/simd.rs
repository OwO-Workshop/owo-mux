//! Zero-dependency ARM64 NEON SIMD byte scanners with portable scalar fallbacks (`RULE-027`, `PROG-095`).

/// Finds the first index in `haystack` equal to `needle`.
#[inline]
pub fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        neon::find_byte_neon(haystack, needle)
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        find_byte_scalar(haystack, needle)
    }
}

/// Finds the first index in `haystack` equal to either `first` or `second`.
#[inline]
pub fn find_any_of_2(haystack: &[u8], first: u8, second: u8) -> Option<usize> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        neon::find_any_of_2_neon(haystack, first, second)
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        find_any_of_2_scalar(haystack, first, second)
    }
}

/// Finds the first index in `haystack` whose unsigned byte value is strictly less than `threshold`.
#[inline]
pub fn find_lt_u8(haystack: &[u8], threshold: u8) -> Option<usize> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        neon::find_lt_u8_neon(haystack, threshold)
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        find_lt_u8_scalar(haystack, threshold)
    }
}

/// Portable scalar reference implementation for `find_byte`.
#[inline]
fn find_byte_scalar(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|&byte| byte == needle)
}

/// Portable scalar reference implementation for `find_any_of_2`.
#[inline]
fn find_any_of_2_scalar(haystack: &[u8], first: u8, second: u8) -> Option<usize> {
    haystack
        .iter()
        .position(|&byte| byte == first || byte == second)
}

/// Portable scalar reference implementation for `find_lt_u8`.
#[inline]
fn find_lt_u8_scalar(haystack: &[u8], threshold: u8) -> Option<usize> {
    haystack.iter().position(|&byte| byte < threshold)
}

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod neon {
    use std::arch::aarch64::{
        uint8x16_t, vceqq_u8, vcltq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vorrq_u8,
        vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
    };

    use super::{find_any_of_2_scalar, find_byte_scalar, find_lt_u8_scalar};

    /// Width in bytes of a single 128-bit ARM64 NEON vector (`uint8x16_t`).
    const NEON_LANE_BYTES: usize = 16;
    /// Width in bytes of one 4x unrolled ARM64 NEON scan iteration (`4 * uint8x16_t`).
    const NEON_CHUNK_BYTES: usize = 64;
    /// Byte offset of the second vector in a 64-byte unrolled NEON chunk.
    const NEON_LANE2_OFFSET: usize = 16;
    /// Byte offset of the third vector in a 64-byte unrolled NEON chunk.
    const NEON_LANE3_OFFSET: usize = 32;
    /// Byte offset of the fourth vector in a 64-byte unrolled NEON chunk.
    const NEON_LANE4_OFFSET: usize = 48;
    /// Right shift packing each 16-bit pair of `0x00`/`0xFF` lane masks into two 4-bit nibbles.
    const NEON_NARROW_SHIFT: i32 = 4;
    /// Bit shift converting a 4-bit-per-lane narrowed NEON mask bit index into a byte lane index.
    const NIBBLE_MASK_SHIFT: u32 = 2;

    /// Extracts the lowest matching byte lane (`0..16`) from a NEON comparison mask (`0x00`/`0xFF` lanes).
    #[inline(always)]
    fn first_match_lane(mask: uint8x16_t) -> Option<usize> {
        // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`; these intrinsics operate purely on register values.
        let bits = unsafe {
            let narrowed = vshrn_n_u16::<NEON_NARROW_SHIFT>(vreinterpretq_u16_u8(mask));
            vget_lane_u64::<0>(vreinterpret_u64_u8(narrowed))
        };
        if bits != 0 {
            Some((bits.trailing_zeros() >> NIBBLE_MASK_SHIFT) as usize)
        } else {
            None
        }
    }

    /// Returns the first matching byte offset (`0..64`) across four consecutive NEON comparison masks.
    #[inline(always)]
    fn first_match_in_4x16(
        mask0: uint8x16_t,
        mask1: uint8x16_t,
        mask2: uint8x16_t,
        mask3: uint8x16_t,
    ) -> Option<usize> {
        if let Some(lane) = first_match_lane(mask0) {
            return Some(lane);
        }
        if let Some(lane) = first_match_lane(mask1) {
            return Some(NEON_LANE2_OFFSET + lane);
        }
        if let Some(lane) = first_match_lane(mask2) {
            return Some(NEON_LANE3_OFFSET + lane);
        }
        first_match_lane(mask3).map(|lane| NEON_LANE4_OFFSET + lane)
    }

    /// Shared 64 B/iter (`4x uint8x16_t`) NEON scan driver with 16 B tail and overlapping final 16 B vector.
    #[inline(always)]
    fn scan_neon(
        haystack: &[u8],
        scalar_fallback: impl FnOnce(&[u8]) -> Option<usize>,
        match_vec: impl Fn(uint8x16_t) -> uint8x16_t,
    ) -> Option<usize> {
        let len = haystack.len();
        if len < NEON_LANE_BYTES {
            return scalar_fallback(haystack);
        }

        let ptr = haystack.as_ptr();
        let mut offset = 0usize;

        while len - offset >= NEON_CHUNK_BYTES {
            // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`, loop guard `len - offset >= 64` guarantees `[offset..offset + 64]` is in-bounds of `haystack`, and `vld1q_u8` supports arbitrary byte alignment.
            let (vec0, vec1, vec2, vec3) = unsafe {
                (
                    vld1q_u8(ptr.add(offset)),
                    vld1q_u8(ptr.add(offset + NEON_LANE2_OFFSET)),
                    vld1q_u8(ptr.add(offset + NEON_LANE3_OFFSET)),
                    vld1q_u8(ptr.add(offset + NEON_LANE4_OFFSET)),
                )
            };

            let mask0 = match_vec(vec0);
            let mask1 = match_vec(vec1);
            let mask2 = match_vec(vec2);
            let mask3 = match_vec(vec3);

            // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`; `vorrq_u8` and `vmaxvq_u8` operate purely on registers.
            let any_hit = unsafe {
                let any = vorrq_u8(vorrq_u8(mask0, mask1), vorrq_u8(mask2, mask3));
                vmaxvq_u8(any) != 0
            };
            if any_hit && let Some(match_offset) = first_match_in_4x16(mask0, mask1, mask2, mask3) {
                return Some(offset + match_offset);
            }
            offset += NEON_CHUNK_BYTES;
        }

        while len - offset >= NEON_LANE_BYTES {
            // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`, loop guard `len - offset >= 16` guarantees `[offset..offset + 16]` is in-bounds of `haystack`, and `vld1q_u8` supports arbitrary byte alignment.
            let vec = unsafe { vld1q_u8(ptr.add(offset)) };
            if let Some(lane) = first_match_lane(match_vec(vec)) {
                return Some(offset + lane);
            }
            offset += NEON_LANE_BYTES;
        }

        if offset < len {
            let tail_offset = len - NEON_LANE_BYTES;
            // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`, early return ensures `len >= 16` so `[tail_offset..len]` is 16 in-bounds bytes, `vld1q_u8` supports arbitrary byte alignment, and prior loops proved `[0..offset]` has no match.
            let vec = unsafe { vld1q_u8(ptr.add(tail_offset)) };
            if let Some(lane) = first_match_lane(match_vec(vec)) {
                return Some(tail_offset + lane);
            }
        }

        None
    }

    /// 64 B/iter ARM64 NEON implementation of `find_byte`.
    #[inline]
    pub(super) fn find_byte_neon(haystack: &[u8], needle: u8) -> Option<usize> {
        // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`; `vdupq_n_u8` operates purely on registers.
        let needle_vec = unsafe { vdupq_n_u8(needle) };
        scan_neon(
            haystack,
            |slice| find_byte_scalar(slice, needle),
            |vec| {
                // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`; `vceqq_u8` operates purely on registers.
                unsafe { vceqq_u8(vec, needle_vec) }
            },
        )
    }

    /// 64 B/iter ARM64 NEON implementation of `find_any_of_2`.
    #[inline]
    pub(super) fn find_any_of_2_neon(haystack: &[u8], first: u8, second: u8) -> Option<usize> {
        // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`; `vdupq_n_u8` operates purely on registers.
        let (first_vec, second_vec) = unsafe { (vdupq_n_u8(first), vdupq_n_u8(second)) };
        scan_neon(
            haystack,
            |slice| find_any_of_2_scalar(slice, first, second),
            |vec| {
                // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`; `vceqq_u8` and `vorrq_u8` operate purely on registers.
                unsafe { vorrq_u8(vceqq_u8(vec, first_vec), vceqq_u8(vec, second_vec)) }
            },
        )
    }

    /// 64 B/iter ARM64 NEON implementation of `find_lt_u8`.
    #[inline]
    pub(super) fn find_lt_u8_neon(haystack: &[u8], threshold: u8) -> Option<usize> {
        // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`; `vdupq_n_u8` operates purely on registers.
        let threshold_vec = unsafe { vdupq_n_u8(threshold) };
        scan_neon(
            haystack,
            |slice| find_lt_u8_scalar(slice, threshold),
            |vec| {
                // SAFETY: `cfg` guarantees `aarch64` with `target_feature = "neon"`; `vcltq_u8` operates purely on registers.
                unsafe { vcltq_u8(vec, threshold_vec) }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        find_any_of_2, find_any_of_2_scalar, find_byte, find_byte_scalar, find_lt_u8,
        find_lt_u8_scalar,
    };

    /// Deterministic xorshift64 PRNG so randomized SIMD parity tests are reproducible.
    struct XorShift64(u64);

    impl XorShift64 {
        /// Advances the PRNG state and returns the next pseudo-random `u64`.
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        /// Returns the low byte of the next pseudo-random word.
        fn next_u8(&mut self) -> u8 {
            self.next_u64() as u8
        }

        /// Returns a pseudo-random index in `0..upper_exclusive`, or `0` when `upper_exclusive == 0`.
        fn next_usize(&mut self, upper_exclusive: usize) -> usize {
            if upper_exclusive == 0 {
                0
            } else {
                (self.next_u64() as usize) % upper_exclusive
            }
        }
    }

    #[test]
    fn find_byte_matches_scalar_across_all_alignments_lengths_and_lanes() {
        let mut backing = vec![0x41u8; 512];

        for align in 0..=128 {
            for len in 0..=160 {
                let slice = &backing[align..align + len];
                assert_eq!(
                    find_byte(slice, 0x1B),
                    find_byte_scalar(slice, 0x1B),
                    "unexpected match for align={align} len={len}"
                );
            }
        }

        for align in 0..=128 {
            for len in [
                1, 2, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 80, 127, 128, 129,
            ] {
                for pos in 0..len {
                    backing[align + pos] = 0x1B;
                    let slice = &backing[align..align + len];
                    assert_eq!(
                        find_byte(slice, 0x1B),
                        find_byte_scalar(slice, 0x1B),
                        "mismatch for align={align} len={len} pos={pos}"
                    );
                    backing[align + pos] = 0x41;
                }
            }
        }
    }

    #[test]
    fn find_byte_returns_first_match_when_multiple_lanes_match() {
        let mut buf = vec![b'x'; 192];
        for first in 0..128 {
            for second in [first + 1, first + 15, first + 16, first + 63] {
                if second >= buf.len() {
                    continue;
                }
                buf[first] = b'\n';
                buf[second] = b'\n';
                assert_eq!(
                    find_byte(&buf, b'\n'),
                    Some(first),
                    "expected first={first} over second={second}"
                );
                buf[first] = b'x';
                buf[second] = b'x';
            }
        }
    }

    #[test]
    fn find_any_of_2_matches_scalar_across_alignments_and_needle_orders() {
        let mut backing = vec![0x55u8; 512];

        for align in 0..=128 {
            for len in [0, 1, 15, 16, 17, 31, 32, 63, 64, 65, 128, 145] {
                let slice = &backing[align..align + len];
                assert_eq!(
                    find_any_of_2(slice, 0x1B, 0x07),
                    find_any_of_2_scalar(slice, 0x1B, 0x07)
                );
            }
        }

        for align in 0..=128 {
            for len in [1, 15, 16, 17, 63, 64, 65, 130] {
                for pos in 0..len {
                    for &needle in &[0x1B, 0x07] {
                        backing[align + pos] = needle;
                        let slice = &backing[align..align + len];
                        assert_eq!(
                            find_any_of_2(slice, 0x1B, 0x07),
                            find_any_of_2_scalar(slice, 0x1B, 0x07),
                            "mismatch for align={align} len={len} pos={pos} needle={needle:#x}"
                        );
                        if pos + 5 < len {
                            let other = if needle == 0x1B { 0x07 } else { 0x1B };
                            backing[align + pos + 5] = other;
                            assert_eq!(
                                find_any_of_2(&backing[align..align + len], 0x1B, 0x07),
                                Some(pos)
                            );
                            backing[align + pos + 5] = 0x55;
                        }
                        backing[align + pos] = 0x55;
                    }
                }
            }
        }

        let identical_needles = b"hello\x07world";
        assert_eq!(find_any_of_2(identical_needles, 0x07, 0x07), Some(5));
    }

    #[test]
    fn find_lt_u8_honors_unsigned_boundaries_across_alignments_and_lanes() {
        let thresholds = [0x00u8, 0x01, 0x20, 0x7F, 0x80, 0xFE, 0xFF];
        for &threshold in &thresholds {
            let mut backing = vec![threshold; 320];
            for align in 0..=128 {
                for len in [0, 1, 15, 16, 17, 63, 64, 65, 129] {
                    let slice = &backing[align..align + len];
                    assert_eq!(
                        find_lt_u8(slice, threshold),
                        find_lt_u8_scalar(slice, threshold),
                        "threshold={threshold:#x} align={align} len={len} matched equal byte"
                    );
                }
            }

            if threshold > 0 {
                let below = threshold - 1;
                for align in 0..=128 {
                    for len in [1, 15, 16, 17, 63, 64, 65] {
                        for pos in 0..len {
                            backing[align + pos] = below;
                            let slice = &backing[align..align + len];
                            assert_eq!(
                                find_lt_u8(slice, threshold),
                                find_lt_u8_scalar(slice, threshold),
                                "threshold={threshold:#x} align={align} len={len} pos={pos}"
                            );
                            backing[align + pos] = threshold;
                        }
                    }
                }
            }
        }

        let mut wide_utf8 = vec![0x80u8; 140];
        for (idx, slot) in wide_utf8.iter_mut().enumerate() {
            *slot = match idx % 4 {
                0 => 0x80,
                1 => 0xC3,
                2 => 0xFE,
                _ => 0xFF,
            };
        }
        assert_eq!(find_lt_u8(&wide_utf8, 0x20), None);
        assert_eq!(find_lt_u8(&wide_utf8, 0x80), None);
        wide_utf8[97] = 0x1F;
        assert_eq!(find_lt_u8(&wide_utf8, 0x20), Some(97));
        assert_eq!(find_lt_u8(&[0xFFu8; 96], 0xFF), None);
    }

    #[test]
    fn simd_scanners_match_scalar_reference_on_randomized_corpus() {
        let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
        let mut backing = vec![0u8; 640];

        for _ in 0..2_000 {
            let align = rng.next_usize(129);
            let len = rng.next_usize(512);
            let mode = rng.next_usize(3);
            for slot in &mut backing[align..align + len] {
                *slot = match mode {
                    0 => 0x20u8.wrapping_add(rng.next_u8() % 95),
                    1 => rng.next_u8(),
                    _ => {
                        if rng.next_usize(64) == 0 {
                            rng.next_u8()
                        } else {
                            0x61
                        }
                    }
                };
            }
            let slice = &backing[align..align + len];

            let needle = rng.next_u8();
            assert_eq!(find_byte(slice, needle), find_byte_scalar(slice, needle));

            let a = rng.next_u8();
            let b = rng.next_u8();
            assert_eq!(
                find_any_of_2(slice, a, b),
                find_any_of_2_scalar(slice, a, b)
            );

            let threshold = rng.next_u8();
            assert_eq!(
                find_lt_u8(slice, threshold),
                find_lt_u8_scalar(slice, threshold)
            );
        }
    }
}
