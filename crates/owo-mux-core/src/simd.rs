//! Zero-dependency ARM64 NEON SIMD byte scanners with portable scalar fallbacks (`RULE-027`, `PROG-095`).

/// Lower bound of ECMA-48 CSI parameter and intermediate bytes (`0x20..=0x3F`).
const CSI_PARAM_MIN: u8 = 0x20;
/// Upper bound of ECMA-48 CSI parameter and intermediate bytes (`0x20..=0x3F`).
const CSI_PARAM_MAX: u8 = 0x3F;
/// Bit 5 ASCII lowercase fold mask (`'A' | 0x20 == 'a'`).
const ASCII_LOWER_BIT: u8 = 0x20;

/// Finds the first index in `haystack` equal to `needle`.
#[inline]
pub fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`.
        unsafe { neon::find_byte_neon(haystack, needle) }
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
        // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`.
        unsafe { neon::find_any_of_2_neon(haystack, first, second) }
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

/// Finds the first index in `haystack` equal to `first`, `second`, or `third`.
#[inline]
pub fn find_any_of_3(haystack: &[u8], first: u8, second: u8, third: u8) -> Option<usize> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`.
        unsafe { neon::find_any_of_3_neon(haystack, first, second, third) }
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        find_any_of_3_scalar(haystack, first, second, third)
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
        // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`.
        unsafe { neon::find_lt_u8_neon(haystack, threshold) }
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

/// Finds the first index in `haystack` outside ECMA-48 CSI parameter/intermediate bytes (`0x20..=0x3F`).
#[inline]
pub fn find_outside_csi_params(haystack: &[u8]) -> Option<usize> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`.
        unsafe { neon::find_outside_csi_params_neon(haystack) }
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        find_outside_csi_params_scalar(haystack)
    }
}

/// Single-pass tri-trigram filter returning `true` when `haystack` contains ASCII case-insensitive `"art"`, `".ht"`, or `".md"`.
#[inline]
pub fn contains_artifact_hint(haystack: &[u8]) -> bool {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        // SAFETY: `cfg` guarantees `aarch64` little-endian with `target_feature = "neon"`.
        unsafe { neon::contains_artifact_hint_neon(haystack) }
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        contains_artifact_hint_scalar(haystack)
    }
}

/// Returns `true` when ASCII `needle_lower` is an ASCII case-insensitive ordered subsequence of `haystack`.
#[inline]
pub fn is_ascii_subsequence_ci(needle_lower: &[u8], haystack: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let mut cursor = 0usize;
    for (idx, &raw_needle) in needle_lower.iter().enumerate() {
        let remaining_needle = needle_lower.len() - idx;
        let Some(remaining_haystack) = haystack.get(cursor..) else {
            return false;
        };
        if remaining_haystack.len() < remaining_needle {
            return false;
        }
        let lower = raw_needle.to_ascii_lowercase();
        if lower.is_ascii_lowercase() {
            let upper = lower & !ASCII_LOWER_BIT;
            if remaining_haystack[0] == lower || remaining_haystack[0] == upper {
                cursor += 1;
                continue;
            }
            let Some(rel) = find_any_of_2(&remaining_haystack[1..], lower, upper) else {
                return false;
            };
            cursor += rel + 2;
        } else {
            if remaining_haystack[0] == raw_needle {
                cursor += 1;
                continue;
            }
            let Some(rel) = find_byte(&remaining_haystack[1..], raw_needle) else {
                return false;
            };
            cursor += rel + 2;
        }
    }
    true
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

/// Portable scalar reference implementation for `find_any_of_3`.
#[inline]
fn find_any_of_3_scalar(haystack: &[u8], first: u8, second: u8, third: u8) -> Option<usize> {
    haystack
        .iter()
        .position(|&byte| byte == first || byte == second || byte == third)
}

/// Portable scalar reference implementation for `find_lt_u8`.
#[inline]
fn find_lt_u8_scalar(haystack: &[u8], threshold: u8) -> Option<usize> {
    haystack.iter().position(|&byte| byte < threshold)
}

/// Portable scalar reference implementation for `find_outside_csi_params`.
#[inline]
fn find_outside_csi_params_scalar(haystack: &[u8]) -> Option<usize> {
    haystack
        .iter()
        .position(|&byte| !(CSI_PARAM_MIN..=CSI_PARAM_MAX).contains(&byte))
}

/// Portable scalar reference implementation for `contains_artifact_hint`.
#[inline]
fn contains_artifact_hint_scalar(haystack: &[u8]) -> bool {
    haystack.windows(3).any(|window| {
        let mid = window[1] | ASCII_LOWER_BIT;
        let last = window[2] | ASCII_LOWER_BIT;
        if last == b't' {
            ((window[0] | ASCII_LOWER_BIT) == b'a' && mid == b'r')
                || (window[0] == b'.' && mid == b'h')
        } else {
            window[0] == b'.' && mid == b'm' && last == b'd'
        }
    })
}

/// Portable scalar reference implementation for `is_ascii_subsequence_ci`.
#[cfg(test)]
#[inline]
fn is_ascii_subsequence_ci_scalar(needle_lower: &[u8], haystack: &[u8]) -> bool {
    let mut needle_iter = needle_lower.iter().copied();
    let Some(mut expected) = needle_iter.next().map(|byte| byte.to_ascii_lowercase()) else {
        return true;
    };
    for &byte in haystack {
        if byte.to_ascii_lowercase() == expected {
            let Some(next) = needle_iter.next() else {
                return true;
            };
            expected = next.to_ascii_lowercase();
        }
    }
    false
}

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod neon {
    use std::arch::aarch64::{
        uint8x16_t, vandq_u8, vceqq_u8, vcgeq_u8, vcltq_u8, vdupq_n_u8, vextq_u8, vget_lane_u64,
        vld1q_u8, vmaxvq_u8, vorrq_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
        vsubq_u8,
    };

    use super::{
        ASCII_LOWER_BIT, CSI_PARAM_MAX, CSI_PARAM_MIN, contains_artifact_hint_scalar,
        find_any_of_2_scalar, find_any_of_3_scalar, find_byte_scalar, find_lt_u8_scalar,
        find_outside_csi_params_scalar,
    };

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
    /// Span width of `CSI_PARAM_MIN..=CSI_PARAM_MAX` (`0x20` bytes) for unsigned range folding.
    const CSI_PARAM_SPAN: u8 = CSI_PARAM_MAX - CSI_PARAM_MIN + 1;
    /// Minimum slice length for one 16-lane trigram NEON window (`16 + 2` bytes).
    const TRIGRAM_MIN_NEON_BYTES: usize = NEON_LANE_BYTES + 2;
    /// Minimum remaining bytes for one 64 B/iter trigram step plus its 16-byte lookahead vector.
    const TRIGRAM_CHUNK_LOOKAHEAD_BYTES: usize = NEON_CHUNK_BYTES + NEON_LANE_BYTES;
    /// Minimum remaining bytes for one 16 B/iter trigram step plus its 16-byte lookahead vector.
    const TRIGRAM_LANE_LOOKAHEAD_BYTES: usize = NEON_LANE_BYTES * 2;

    /// Loads 16 unaligned bytes from `haystack[offset..offset + 16]` with bounds verification that LLVM elides inside guarded loops.
    #[inline]
    #[target_feature(enable = "neon")]
    fn load_u8x16(haystack: &[u8], offset: usize) -> uint8x16_t {
        match haystack.get(offset..offset.saturating_add(NEON_LANE_BYTES)) {
            Some(window) => {
                // SAFETY: `window.len() == 16`, `vld1q_u8` supports arbitrary byte alignment, and `target_feature(enable = "neon")` holds.
                unsafe { vld1q_u8(window.as_ptr()) }
            }
            None => vdupq_n_u8(0),
        }
    }

    /// Extracts the lowest matching byte lane (`0..16`) from a NEON comparison mask (`0x00`/`0xFF` lanes).
    #[inline]
    #[target_feature(enable = "neon")]
    fn first_match_lane(mask: uint8x16_t) -> Option<usize> {
        let narrowed = vshrn_n_u16::<NEON_NARROW_SHIFT>(vreinterpretq_u16_u8(mask));
        let bits = vget_lane_u64::<0>(vreinterpret_u64_u8(narrowed));
        if bits != 0 {
            Some((bits.trailing_zeros() >> NIBBLE_MASK_SHIFT) as usize)
        } else {
            None
        }
    }

    /// Returns the first matching byte offset (`0..64`) across four consecutive NEON comparison masks.
    #[inline]
    #[target_feature(enable = "neon")]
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
    #[inline]
    #[target_feature(enable = "neon")]
    fn scan_neon(
        haystack: &[u8],
        scalar_fallback: impl FnOnce(&[u8]) -> Option<usize>,
        match_vec: impl Fn(uint8x16_t) -> uint8x16_t,
    ) -> Option<usize> {
        let len = haystack.len();
        if len < NEON_LANE_BYTES {
            return scalar_fallback(haystack);
        }

        let mut offset = 0usize;

        while len - offset >= NEON_CHUNK_BYTES {
            let vec0 = load_u8x16(haystack, offset);
            let vec1 = load_u8x16(haystack, offset + NEON_LANE2_OFFSET);
            let vec2 = load_u8x16(haystack, offset + NEON_LANE3_OFFSET);
            let vec3 = load_u8x16(haystack, offset + NEON_LANE4_OFFSET);

            let mask0 = match_vec(vec0);
            let mask1 = match_vec(vec1);
            let mask2 = match_vec(vec2);
            let mask3 = match_vec(vec3);

            let any = vorrq_u8(vorrq_u8(mask0, mask1), vorrq_u8(mask2, mask3));
            if vmaxvq_u8(any) != 0
                && let Some(match_offset) = first_match_in_4x16(mask0, mask1, mask2, mask3)
            {
                return Some(offset + match_offset);
            }
            offset += NEON_CHUNK_BYTES;
        }

        while len - offset >= NEON_LANE_BYTES {
            let vec = load_u8x16(haystack, offset);
            if let Some(lane) = first_match_lane(match_vec(vec)) {
                return Some(offset + lane);
            }
            offset += NEON_LANE_BYTES;
        }

        if offset < len {
            let tail_offset = len - NEON_LANE_BYTES;
            let vec = load_u8x16(haystack, tail_offset);
            if let Some(lane) = first_match_lane(match_vec(vec)) {
                return Some(tail_offset + lane);
            }
        }

        None
    }

    /// 64 B/iter ARM64 NEON implementation of `find_byte`.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn find_byte_neon(haystack: &[u8], needle: u8) -> Option<usize> {
        let needle_vec = vdupq_n_u8(needle);
        scan_neon(
            haystack,
            |slice| find_byte_scalar(slice, needle),
            |vec| vceqq_u8(vec, needle_vec),
        )
    }

    /// 64 B/iter ARM64 NEON implementation of `find_any_of_2`.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn find_any_of_2_neon(haystack: &[u8], first: u8, second: u8) -> Option<usize> {
        let first_vec = vdupq_n_u8(first);
        let second_vec = vdupq_n_u8(second);
        scan_neon(
            haystack,
            |slice| find_any_of_2_scalar(slice, first, second),
            |vec| vorrq_u8(vceqq_u8(vec, first_vec), vceqq_u8(vec, second_vec)),
        )
    }

    /// 64 B/iter ARM64 NEON implementation of `find_any_of_3`.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn find_any_of_3_neon(
        haystack: &[u8],
        first: u8,
        second: u8,
        third: u8,
    ) -> Option<usize> {
        let first_vec = vdupq_n_u8(first);
        let second_vec = vdupq_n_u8(second);
        let third_vec = vdupq_n_u8(third);
        scan_neon(
            haystack,
            |slice| find_any_of_3_scalar(slice, first, second, third),
            |vec| {
                vorrq_u8(
                    vorrq_u8(vceqq_u8(vec, first_vec), vceqq_u8(vec, second_vec)),
                    vceqq_u8(vec, third_vec),
                )
            },
        )
    }

    /// 64 B/iter ARM64 NEON implementation of `find_lt_u8`.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn find_lt_u8_neon(haystack: &[u8], threshold: u8) -> Option<usize> {
        let threshold_vec = vdupq_n_u8(threshold);
        scan_neon(
            haystack,
            |slice| find_lt_u8_scalar(slice, threshold),
            |vec| vcltq_u8(vec, threshold_vec),
        )
    }

    /// ARM64 NEON implementation of `find_outside_csi_params` checking the first 16 B vector directly for short SGR sequences before 64 B/iter scanning.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn find_outside_csi_params_neon(haystack: &[u8]) -> Option<usize> {
        let len = haystack.len();
        if len < NEON_LANE_BYTES {
            return find_outside_csi_params_scalar(haystack);
        }
        let csi_base = vdupq_n_u8(CSI_PARAM_MIN);
        let csi_span = vdupq_n_u8(CSI_PARAM_SPAN);
        let first_vec = load_u8x16(haystack, 0);
        if let Some(lane) = first_match_lane(vcgeq_u8(vsubq_u8(first_vec, csi_base), csi_span)) {
            return Some(lane);
        }
        scan_neon(
            &haystack[NEON_LANE_BYTES..],
            find_outside_csi_params_scalar,
            |vec| vcgeq_u8(vsubq_u8(vec, csi_base), csi_span),
        )
        .map(|offset| NEON_LANE_BYTES + offset)
    }

    /// Pre-splatted NEON constant vectors shared by the `"art"` || `".ht"` || `".md"` tri-trigram matcher.
    #[derive(Clone, Copy)]
    struct ArtifactHintVectors {
        /// Bit 5 ASCII lowercase fold mask (`0x20`).
        v_low: uint8x16_t,
        /// Splatted lowercase `'a'`.
        v_a: uint8x16_t,
        /// Splatted lowercase `'r'`.
        v_r: uint8x16_t,
        /// Splatted lowercase `'t'`.
        v_t: uint8x16_t,
        /// Splatted literal `'.'`.
        v_dot: uint8x16_t,
        /// Splatted lowercase `'h'`.
        v_h: uint8x16_t,
        /// Splatted lowercase `'m'`.
        v_m: uint8x16_t,
        /// Splatted lowercase `'d'`.
        v_d: uint8x16_t,
    }

    impl ArtifactHintVectors {
        /// Broadcasts all eight constant byte lanes into NEON registers once per scan.
        #[inline]
        #[target_feature(enable = "neon")]
        fn new() -> Self {
            Self {
                v_low: vdupq_n_u8(ASCII_LOWER_BIT),
                v_a: vdupq_n_u8(b'a'),
                v_r: vdupq_n_u8(b'r'),
                v_t: vdupq_n_u8(b't'),
                v_dot: vdupq_n_u8(b'.'),
                v_h: vdupq_n_u8(b'h'),
                v_m: vdupq_n_u8(b'm'),
                v_d: vdupq_n_u8(b'd'),
            }
        }

        /// Computes the 16-lane match mask for `"art"` || `".ht"` || `".md"` given raw lane 0 and lowercased lanes 0..=2.
        #[inline]
        #[target_feature(enable = "neon")]
        fn eval(
            self,
            raw0: uint8x16_t,
            l0: uint8x16_t,
            l1: uint8x16_t,
            l2: uint8x16_t,
        ) -> uint8x16_t {
            let is_dot = vceqq_u8(raw0, self.v_dot);
            let art_prefix = vandq_u8(vceqq_u8(l0, self.v_a), vceqq_u8(l1, self.v_r));
            let dot_h_prefix = vandq_u8(is_dot, vceqq_u8(l1, self.v_h));
            let t_hit = vandq_u8(vorrq_u8(art_prefix, dot_h_prefix), vceqq_u8(l2, self.v_t));
            let dot_md_hit =
                vandq_u8(vandq_u8(is_dot, vceqq_u8(l1, self.v_m)), vceqq_u8(l2, self.v_d));
            vorrq_u8(t_hit, dot_md_hit)
        }

        /// Evaluates 16 consecutive dual-trigram starts using adjacent vectors via `vextq_u8`.
        #[inline]
        #[target_feature(enable = "neon")]
        fn hit_ext(self, raw0: uint8x16_t, lower0: uint8x16_t, lower1: uint8x16_t) -> uint8x16_t {
            let l1 = vextq_u8::<1>(lower0, lower1);
            let l2 = vextq_u8::<2>(lower0, lower1);
            self.eval(raw0, lower0, l1, l2)
        }

        /// Evaluates 16 consecutive dual-trigram starts at `offset` using three overlapping 16 B loads.
        #[inline]
        #[target_feature(enable = "neon")]
        fn hit_window(self, haystack: &[u8], offset: usize) -> bool {
            let raw0 = load_u8x16(haystack, offset);
            let raw1 = load_u8x16(haystack, offset + 1);
            let raw2 = load_u8x16(haystack, offset + 2);
            let l0 = vorrq_u8(raw0, self.v_low);
            let l1 = vorrq_u8(raw1, self.v_low);
            let l2 = vorrq_u8(raw2, self.v_low);
            vmaxvq_u8(self.eval(raw0, l0, l1, l2)) != 0
        }
    }

    /// Single-pass 64 B/iter ARM64 NEON tri-trigram matcher for ASCII case-insensitive `"art"`, `".ht"`, or `".md"`.
    #[inline]
    #[target_feature(enable = "neon")]
    pub(super) fn contains_artifact_hint_neon(haystack: &[u8]) -> bool {
        let len = haystack.len();
        if len < TRIGRAM_MIN_NEON_BYTES {
            return contains_artifact_hint_scalar(haystack);
        }

        let vecs = ArtifactHintVectors::new();

        let mut offset = 0usize;
        let mut v0 = load_u8x16(haystack, 0);
        let mut l0 = vorrq_u8(v0, vecs.v_low);

        while len - offset >= TRIGRAM_CHUNK_LOOKAHEAD_BYTES {
            let v1 = load_u8x16(haystack, offset + NEON_LANE2_OFFSET);
            let v2 = load_u8x16(haystack, offset + NEON_LANE3_OFFSET);
            let v3 = load_u8x16(haystack, offset + NEON_LANE4_OFFSET);
            let v4 = load_u8x16(haystack, offset + NEON_CHUNK_BYTES);
            let l1 = vorrq_u8(v1, vecs.v_low);
            let l2 = vorrq_u8(v2, vecs.v_low);
            let l3 = vorrq_u8(v3, vecs.v_low);
            let l4 = vorrq_u8(v4, vecs.v_low);

            let hit0 = vecs.hit_ext(v0, l0, l1);
            let hit1 = vecs.hit_ext(v1, l1, l2);
            let hit2 = vecs.hit_ext(v2, l2, l3);
            let hit3 = vecs.hit_ext(v3, l3, l4);
            let any = vorrq_u8(vorrq_u8(hit0, hit1), vorrq_u8(hit2, hit3));
            if vmaxvq_u8(any) != 0 {
                return true;
            }
            offset += NEON_CHUNK_BYTES;
            v0 = v4;
            l0 = l4;
        }

        while len - offset >= TRIGRAM_LANE_LOOKAHEAD_BYTES {
            let v1 = load_u8x16(haystack, offset + NEON_LANE_BYTES);
            let l1 = vorrq_u8(v1, vecs.v_low);
            if vmaxvq_u8(vecs.hit_ext(v0, l0, l1)) != 0 {
                return true;
            }
            offset += NEON_LANE_BYTES;
            v0 = v1;
            l0 = l1;
        }

        if len - offset > TRIGRAM_MIN_NEON_BYTES && vecs.hit_window(haystack, offset) {
            return true;
        }

        vecs.hit_window(haystack, len - TRIGRAM_MIN_NEON_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        contains_artifact_hint, contains_artifact_hint_scalar, find_any_of_2, find_any_of_2_scalar,
        find_any_of_3, find_any_of_3_scalar, find_byte, find_byte_scalar, find_lt_u8,
        find_lt_u8_scalar, find_outside_csi_params, find_outside_csi_params_scalar,
        is_ascii_subsequence_ci, is_ascii_subsequence_ci_scalar,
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

            let c = rng.next_u8();
            assert_eq!(
                find_any_of_3(slice, a, b, c),
                find_any_of_3_scalar(slice, a, b, c)
            );

            assert_eq!(
                find_outside_csi_params(slice),
                find_outside_csi_params_scalar(slice)
            );

            assert_eq!(
                contains_artifact_hint(slice),
                contains_artifact_hint_scalar(slice)
            );

            let needle_len = rng.next_usize(10);
            let mut needle = Vec::with_capacity(needle_len);
            for _ in 0..needle_len {
                let raw = 0x20u8.wrapping_add(rng.next_u8() % 95);
                needle.push(raw.to_ascii_lowercase());
            }
            assert_eq!(
                is_ascii_subsequence_ci(&needle, slice),
                is_ascii_subsequence_ci_scalar(&needle, slice)
            );
        }
    }

    #[test]
    fn find_any_of_3_matches_scalar_across_alignments_lengths_and_lanes() {
        let mut backing = vec![0x55u8; 640];

        for align in 0..=128 {
            for len in [0, 1, 15, 16, 17, 31, 32, 63, 64, 65, 128, 256, 512] {
                let slice = &backing[align..align + len];
                assert_eq!(
                    find_any_of_3(slice, 0x1B, b'\n', b'\r'),
                    find_any_of_3_scalar(slice, 0x1B, b'\n', b'\r'),
                    "unexpected match for align={align} len={len}"
                );
            }
        }

        for align in 0..=128 {
            for len in [1, 15, 16, 17, 63, 64, 65, 130] {
                for pos in 0..len {
                    for &needle in &[0x1B, b'\n', b'\r'] {
                        backing[align + pos] = needle;
                        let slice = &backing[align..align + len];
                        assert_eq!(
                            find_any_of_3(slice, 0x1B, b'\n', b'\r'),
                            find_any_of_3_scalar(slice, 0x1B, b'\n', b'\r'),
                            "mismatch for align={align} len={len} pos={pos} needle={needle:#x}"
                        );
                        if pos + 3 < len {
                            let later = match needle {
                                0x1B => b'\r',
                                b'\n' => 0x1B,
                                _ => b'\n',
                            };
                            backing[align + pos + 3] = later;
                            assert_eq!(
                                find_any_of_3(&backing[align..align + len], 0x1B, b'\n', b'\r'),
                                Some(pos)
                            );
                            backing[align + pos + 3] = 0x55;
                        }
                        backing[align + pos] = 0x55;
                    }
                }
            }
        }

        assert_eq!(find_any_of_3(b"abc\rdef", b'\r', b'\r', b'\r'), Some(3));
    }

    #[test]
    fn find_outside_csi_params_honors_range_boundaries_across_alignments_and_lengths() {
        let mut backing = vec![b';'; 640];
        for (idx, slot) in backing.iter_mut().enumerate() {
            *slot = 0x20 + (idx as u8 % 0x20);
        }

        for align in 0..=128 {
            for len in [0, 1, 2, 15, 16, 17, 19, 31, 32, 63, 64, 65, 128, 256, 512] {
                let slice = &backing[align..align + len];
                assert_eq!(
                    find_outside_csi_params(slice),
                    find_outside_csi_params_scalar(slice),
                    "expected None for pure CSI params align={align} len={len}"
                );
            }
        }

        for &outside in &[
            0x00u8, 0x0A, 0x1B, 0x1F, 0x40, b'H', b'm', 0x7E, 0x7F, 0x80, 0xFF,
        ] {
            for align in 0..=128 {
                for len in [1usize, 15, 16, 17, 32, 63, 64, 65, 129] {
                    for pos in [0, 1, len / 2, len.saturating_sub(2), len - 1] {
                        let saved = backing[align + pos];
                        backing[align + pos] = outside;
                        let slice = &backing[align..align + len];
                        assert_eq!(
                            find_outside_csi_params(slice),
                            find_outside_csi_params_scalar(slice),
                            "outside={outside:#x} align={align} len={len} pos={pos}"
                        );
                        backing[align + pos] = saved;
                    }
                }
            }
        }
    }

    #[test]
    fn contains_artifact_hint_matches_scalar_across_alignments_lengths_and_trigram_boundaries() {
        let mut backing = vec![b'x'; 640];

        for align in 0..=128 {
            for len in 0..=160 {
                let slice = &backing[align..align + len];
                assert_eq!(
                    contains_artifact_hint(slice),
                    contains_artifact_hint_scalar(slice),
                    "unexpected hint for align={align} len={len}"
                );
            }
        }

        let trigrams: [&[u8; 3]; 16] = [
            b"art", b"Art", b"ART", b"aRt", b"arT", b"ArT", b"aRT", b"ARt", b".ht", b".HT", b".Ht",
            b".hT", b".md", b".MD", b".Md", b".mD",
        ];

        for align in [0, 1, 7, 15, 16, 17, 31, 63, 64, 127, 128] {
            for len in [
                3, 4, 15, 16, 17, 18, 19, 20, 31, 32, 33, 47, 48, 63, 64, 65, 66, 79, 80, 81, 128,
                145, 256, 512,
            ] {
                for pos in 0..=(len - 3) {
                    let trigram = trigrams[(align + len + pos) % trigrams.len()];
                    backing[align + pos..align + pos + 3].copy_from_slice(trigram);
                    let slice = &backing[align..align + len];
                    assert!(
                        contains_artifact_hint(slice),
                        "missed trigram {trigram:?} at align={align} len={len} pos={pos}"
                    );
                    assert_eq!(
                        contains_artifact_hint(slice),
                        contains_artifact_hint_scalar(slice)
                    );
                    backing[align + pos..align + pos + 3].copy_from_slice(b"xxx");
                }
            }
        }

        let false_triggers: [&[u8]; 12] = [
            b"\x0eht",
            b"xxxxxxxxxxxxxxxx\x0ehtxxxxxxxxxxxxxxxx",
            b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\x0eht",
            b"\x0emd",
            b"xxxxxxxxxxxxxxxx\x0emdxxxxxxxxxxxxxxxx",
            b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\x0emd",
            b"ar",
            b".h",
            b".m",
            b"a.t",
            b"compiling crates/owo-mux-core/src/lib.rs in 1.2s",
            b"xxxxxxxxxxxxxxxx!rtxxxxxxxxxxxxxxxx",
        ];
        for sample in false_triggers {
            assert_eq!(
                contains_artifact_hint(sample),
                contains_artifact_hint_scalar(sample),
                "false trigger mismatch for {sample:?}"
            );
            assert!(!contains_artifact_hint(sample));
        }
    }

    #[test]
    fn is_ascii_subsequence_ci_matches_scalar_across_alignments_lengths_and_punctuation() {
        let mut backing = vec![b'z'; 640];

        for align in 0..=128 {
            for len in [0, 1, 7, 15, 16, 17, 31, 32, 63, 64, 65, 128, 256, 512] {
                let slice = &backing[align..align + len];
                assert!(is_ascii_subsequence_ci(b"", slice));
                assert_eq!(
                    is_ascii_subsequence_ci(b"pal", slice),
                    is_ascii_subsequence_ci_scalar(b"pal", slice)
                );
            }
        }

        for align in [0, 1, 15, 16, 31, 63, 64, 128] {
            for len in [5, 16, 17, 32, 64, 65, 128, 256, 512] {
                let positions = [0, len / 4, len / 2, (3 * len) / 4, len - 1];
                let letters = *b"PaL_0";
                for (&pos, &ch) in positions.iter().zip(letters.iter()) {
                    backing[align + pos] = ch;
                }
                let slice = &backing[align..align + len];
                assert!(is_ascii_subsequence_ci(b"pal_0", slice));
                assert!(is_ascii_subsequence_ci(b"PAL_0", slice));
                assert!(!is_ascii_subsequence_ci(b"pal_1", slice));
                for &pos in &positions {
                    backing[align + pos] = b'z';
                }
            }
        }

        let control_non_matches: [(&[u8], &[u8]); 5] = [
            (b".", b"xxxxxxxxxxxxxxxx\x0exxxxxxxxxxxxxxxx"),
            (b"0", b"xxxxxxxxxxxxxxxx\x10xxxxxxxxxxxxxxxx"),
            (b"-", b"xxxxxxxxxxxxxxxx\x0dxxxxxxxxxxxxxxxx"),
            (b" ", b"xxxxxxxxxxxxxxxx\x00xxxxxxxxxxxxxxxx"),
            (b"_", b"xxxxxxxxxxxxxxxx\x7fxxxxxxxxxxxxxxxx"),
        ];
        for (needle, hay) in control_non_matches {
            assert_eq!(
                is_ascii_subsequence_ci(needle, hay),
                is_ascii_subsequence_ci_scalar(needle, hay)
            );
            assert!(!is_ascii_subsequence_ci(needle, hay));
        }

        assert!(is_ascii_subsequence_ci(
            b"palette.rs",
            b"crates/owo-mux-core/src/Palette.RS"
        ));
        assert!(!is_ascii_subsequence_ci(b"abcd", b"abc"));
    }
}
