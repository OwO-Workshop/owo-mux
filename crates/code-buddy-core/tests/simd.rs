use code_buddy_core::simd::{find_any_of_2, find_byte, find_lt_u8};

/// Simple deterministic xorshift64 PRNG so randomized SIMD parity tests are 100% reproducible.
struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_u8(&mut self) -> u8 {
        self.next_u64() as u8
    }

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
                None,
                "unexpected match for align={align} len={len}"
            );
        }
    }

    for align in 0..=64 {
        for len in [
            1, 2, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 80, 127, 128, 129,
        ] {
            for pos in 0..len {
                backing[align + pos] = 0x1B;
                let slice = &backing[align..align + len];
                assert_eq!(
                    find_byte(slice, 0x1B),
                    Some(pos),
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

    for align in 0..=64 {
        for len in [0, 1, 15, 16, 17, 31, 32, 63, 64, 65, 128, 145] {
            let slice = &backing[align..align + len];
            assert_eq!(find_any_of_2(slice, 0x1B, 0x07), None);
        }
    }

    for align in 0..=32 {
        for len in [1, 15, 16, 17, 63, 64, 65, 130] {
            for pos in 0..len {
                for &needle in &[0x1B, 0x07] {
                    backing[align + pos] = needle;
                    let slice = &backing[align..align + len];
                    assert_eq!(
                        find_any_of_2(slice, 0x1B, 0x07),
                        Some(pos),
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
        let mut backing = vec![threshold; 256];
        for align in 0..=32 {
            for len in [0, 1, 15, 16, 17, 63, 64, 65, 129] {
                assert_eq!(
                    find_lt_u8(&backing[align..align + len], threshold),
                    None,
                    "threshold={threshold:#x} align={align} len={len} matched equal byte"
                );
            }
        }

        if threshold > 0 {
            let below = threshold - 1;
            for align in 0..=16 {
                for len in [1, 15, 16, 17, 63, 64, 65, 130] {
                    for pos in 0..len {
                        backing[align + pos] = below;
                        assert_eq!(
                            find_lt_u8(&backing[align..align + len], threshold),
                            Some(pos),
                            "threshold={threshold:#x} align={align} len={len} pos={pos}"
                        );
                        backing[align + pos] = threshold;
                    }
                }
            }
        }
    }

    let high_bytes = [0x80u8, 0x90, 0xFE, 0xFF, 0x7F, 0x20, 0x1F];
    assert_eq!(find_lt_u8(&high_bytes, 0x20), Some(6));
    assert_eq!(find_lt_u8(&high_bytes, 0x80), Some(4));
    assert_eq!(find_lt_u8(&high_bytes, 0xFF), Some(0));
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
        assert_eq!(
            find_byte(slice, needle),
            slice.iter().position(|&b| b == needle)
        );

        let a = rng.next_u8();
        let b = rng.next_u8();
        assert_eq!(
            find_any_of_2(slice, a, b),
            slice.iter().position(|&byte| byte == a || byte == b)
        );

        let threshold = rng.next_u8();
        assert_eq!(
            find_lt_u8(slice, threshold),
            slice.iter().position(|&byte| byte < threshold)
        );
    }
}
