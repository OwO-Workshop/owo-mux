//! Zero-dependency ARM64 NEON SIMD byte scanners with portable scalar fallbacks (`RULE-027`, `PROG-095`).

/// Width in bytes of a single 128-bit ARM64 NEON vector (`uint8x16_t`).
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
const NEON_LANE_BYTES: usize = 16;
/// Width in bytes of one 4x unrolled ARM64 NEON scan iteration (`4 * uint8x16_t`).
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
const NEON_CHUNK_BYTES: usize = 64;
/// Byte offset of the second vector in a 64-byte unrolled NEON chunk.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
const NEON_LANE2_OFFSET: usize = 16;
/// Byte offset of the third vector in a 64-byte unrolled NEON chunk.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
const NEON_LANE3_OFFSET: usize = 32;
/// Byte offset of the fourth vector in a 64-byte unrolled NEON chunk.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
const NEON_LANE4_OFFSET: usize = 48;
/// Bit shift converting a 4-bit-per-lane narrowed NEON mask bit index into a byte lane index.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
const NIBBLE_MASK_SHIFT: u32 = 2;

/// Finds the first index in `haystack` equal to `needle`.
#[inline]
pub fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        neon::find_byte_neon(haystack, needle)
    }
    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
    {
        find_byte_scalar(haystack, needle)
    }
}

/// Finds the first index in `haystack` equal to either `first` or `second`.
#[inline]
pub fn find_any_of_2(haystack: &[u8], first: u8, second: u8) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        neon::find_any_of_2_neon(haystack, first, second)
    }
    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
    {
        find_any_of_2_scalar(haystack, first, second)
    }
}

/// Finds the first index in `haystack` whose unsigned byte value is strictly less than `threshold`.
#[inline]
pub fn find_lt_u8(haystack: &[u8], threshold: u8) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        neon::find_lt_u8_neon(haystack, threshold)
    }
    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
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

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod neon {
    use std::arch::aarch64::{
        uint8x16_t, vceqq_u8, vcltq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vorrq_u8,
        vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
    };

    use super::{
        NEON_CHUNK_BYTES, NEON_LANE_BYTES, NEON_LANE2_OFFSET, NEON_LANE3_OFFSET, NEON_LANE4_OFFSET,
        NIBBLE_MASK_SHIFT, find_any_of_2_scalar, find_byte_scalar, find_lt_u8_scalar,
    };

    /// Extracts the lowest matching byte lane (`0..16`) from a NEON comparison mask (`0x00`/`0xFF` lanes).
    #[inline(always)]
    fn first_match_lane(mask: uint8x16_t) -> Option<usize> {
        // SAFETY: `aarch64` little-endian guarantees baseline NEON; these intrinsics operate purely on register values.
        let bits = unsafe {
            let narrowed = vshrn_n_u16::<4>(vreinterpretq_u16_u8(mask));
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
        m0: uint8x16_t,
        m1: uint8x16_t,
        m2: uint8x16_t,
        m3: uint8x16_t,
    ) -> Option<usize> {
        if let Some(lane) = first_match_lane(m0) {
            return Some(lane);
        }
        if let Some(lane) = first_match_lane(m1) {
            return Some(NEON_LANE2_OFFSET + lane);
        }
        if let Some(lane) = first_match_lane(m2) {
            return Some(NEON_LANE3_OFFSET + lane);
        }
        first_match_lane(m3).map(|lane| NEON_LANE4_OFFSET + lane)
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

        while offset + NEON_CHUNK_BYTES <= len {
            // SAFETY: Loop guard `offset + 64 <= len` guarantees `ptr.add(offset..offset + 64)` is in-bounds of `haystack`; `vld1q_u8` supports arbitrary byte alignment.
            let hit = unsafe {
                let m0 = match_vec(vld1q_u8(ptr.add(offset)));
                let m1 = match_vec(vld1q_u8(ptr.add(offset + NEON_LANE2_OFFSET)));
                let m2 = match_vec(vld1q_u8(ptr.add(offset + NEON_LANE3_OFFSET)));
                let m3 = match_vec(vld1q_u8(ptr.add(offset + NEON_LANE4_OFFSET)));

                let any = vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3));
                if vmaxvq_u8(any) != 0 {
                    first_match_in_4x16(m0, m1, m2, m3)
                } else {
                    None
                }
            };
            if let Some(rel) = hit {
                return Some(offset + rel);
            }
            offset += NEON_CHUNK_BYTES;
        }

        while offset + NEON_LANE_BYTES <= len {
            // SAFETY: Loop guard `offset + 16 <= len` guarantees `ptr.add(offset..offset + 16)` is in-bounds of `haystack`; `vld1q_u8` supports arbitrary byte alignment.
            let mask = match_vec(unsafe { vld1q_u8(ptr.add(offset)) });
            if let Some(lane) = first_match_lane(mask) {
                return Some(offset + lane);
            }
            offset += NEON_LANE_BYTES;
        }

        if offset < len {
            let tail_offset = len - NEON_LANE_BYTES;
            // SAFETY: Early return ensures `len >= 16`, so `tail_offset = len - 16` cannot underflow and `[tail_offset..len]` is 16 in-bounds bytes; prior loops proved `[0..offset]` has no match.
            let mask = match_vec(unsafe { vld1q_u8(ptr.add(tail_offset)) });
            if let Some(lane) = first_match_lane(mask) {
                return Some(tail_offset + lane);
            }
        }

        None
    }

    /// 64 B/iter ARM64 NEON implementation of `find_byte`.
    #[inline]
    pub(super) fn find_byte_neon(haystack: &[u8], needle: u8) -> Option<usize> {
        // SAFETY: `aarch64` guarantees baseline NEON; `vdupq_n_u8` operates purely on registers.
        let needle_vec = unsafe { vdupq_n_u8(needle) };
        scan_neon(
            haystack,
            |slice| find_byte_scalar(slice, needle),
            |vec| {
                // SAFETY: `aarch64` guarantees baseline NEON; `vceqq_u8` operates purely on registers.
                unsafe { vceqq_u8(vec, needle_vec) }
            },
        )
    }

    /// 64 B/iter ARM64 NEON implementation of `find_any_of_2`.
    #[inline]
    pub(super) fn find_any_of_2_neon(haystack: &[u8], first: u8, second: u8) -> Option<usize> {
        // SAFETY: `aarch64` guarantees baseline NEON; `vdupq_n_u8` operates purely on registers.
        let (first_vec, second_vec) = unsafe { (vdupq_n_u8(first), vdupq_n_u8(second)) };
        scan_neon(
            haystack,
            |slice| find_any_of_2_scalar(slice, first, second),
            |vec| {
                // SAFETY: `aarch64` guarantees baseline NEON; `vceqq_u8` and `vorrq_u8` operate purely on registers.
                unsafe { vorrq_u8(vceqq_u8(vec, first_vec), vceqq_u8(vec, second_vec)) }
            },
        )
    }

    /// 64 B/iter ARM64 NEON implementation of `find_lt_u8`.
    #[inline]
    pub(super) fn find_lt_u8_neon(haystack: &[u8], threshold: u8) -> Option<usize> {
        // SAFETY: `aarch64` guarantees baseline NEON; `vdupq_n_u8` operates purely on registers.
        let threshold_vec = unsafe { vdupq_n_u8(threshold) };
        scan_neon(
            haystack,
            |slice| find_lt_u8_scalar(slice, threshold),
            |vec| {
                // SAFETY: `aarch64` guarantees baseline NEON; `vcltq_u8` operates purely on registers.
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

    #[test]
    fn neon_and_scalar_implementations_agree_on_every_lane_and_alignment() {
        let mut buf = vec![0x42u8; 320];
        for align in 0..=128 {
            for len in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129] {
                let slice = &buf[align..align + len];
                assert_eq!(find_byte(slice, 0x1B), find_byte_scalar(slice, 0x1B));
                assert_eq!(
                    find_any_of_2(slice, 0x1B, 0x07),
                    find_any_of_2_scalar(slice, 0x1B, 0x07)
                );
                assert_eq!(find_lt_u8(slice, 0x20), find_lt_u8_scalar(slice, 0x20));
            }
        }

        for align in 0..=64 {
            for len in [1, 15, 16, 17, 31, 32, 63, 64, 65, 130] {
                for pos in 0..len {
                    buf[align + pos] = 0x07;
                    let slice = &buf[align..align + len];
                    assert_eq!(find_byte(slice, 0x07), find_byte_scalar(slice, 0x07));
                    assert_eq!(
                        find_any_of_2(slice, 0x1B, 0x07),
                        find_any_of_2_scalar(slice, 0x1B, 0x07)
                    );
                    assert_eq!(find_lt_u8(slice, 0x20), find_lt_u8_scalar(slice, 0x20));
                    buf[align + pos] = 0x42;
                }
            }
        }
    }
}
