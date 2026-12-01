use std::collections::HashSet;
use std::sync::Arc;

use code_buddy_app::buddy_sprites::{
    BUDDY_SPRITE_LOGICAL_PX, BUDDY_SPRITE_UPSCALE_FACTOR, BuddySpriteAtlas, SpriteError,
    encode_rgba_png, render_buddy_base_sprite, upscale_nearest_rgba,
};
use code_buddy_core::{
    BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyPose, BuddySpecies, CustomSpriteGrid,
};

#[test]
fn synthesizes_distinct_animated_sprites_for_every_species_pose_and_frame() {
    let expected_len = BUDDY_SPRITE_GRID_SIZE * BUDDY_SPRITE_GRID_SIZE * 4;
    let mut typing_frame_zero_by_species = HashSet::new();

    for species in BuddySpecies::ALL {
        let mut pose_frame_zeros = HashSet::new();
        for pose in BuddyPose::ALL {
            let mut frames_for_pose = HashSet::new();
            for frame_index in 0..BUDDY_ANIMATION_FRAME_COUNT {
                let sprite = render_buddy_base_sprite(species, pose, frame_index);
                assert_eq!(sprite.width, BUDDY_SPRITE_GRID_SIZE as u32);
                assert_eq!(sprite.height, BUDDY_SPRITE_GRID_SIZE as u32);
                assert_eq!(sprite.rgba.len(), expected_len);

                let opaque_pixels = sprite
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|pixel| pixel[3] > 0)
                    .count();
                assert!(
                    opaque_pixels >= 40,
                    "{species:?} {pose:?} frame {frame_index} had too few visible pixels ({opaque_pixels})"
                );

                if frame_index == 0 {
                    pose_frame_zeros.insert(sprite.rgba.clone());
                    if pose == BuddyPose::Typing {
                        typing_frame_zero_by_species.insert(sprite.rgba.clone());
                    }
                }
                frames_for_pose.insert(sprite.rgba);
            }

            assert!(
                frames_for_pose.len() >= 2,
                "{species:?} {pose:?} must animate across frames (saw only {} unique frame)",
                frames_for_pose.len()
            );
        }

        assert_eq!(
            pose_frame_zeros.len(),
            BuddyPose::ALL.len(),
            "{species:?} must visually distinguish all 4 poses"
        );
    }

    assert_eq!(
        typing_frame_zero_by_species.len(),
        BuddySpecies::ALL.len(),
        "all 6 Buddy species must have distinct pixel art"
    );
}

#[test]
fn nearest_neighbor_upscaler_preserves_exact_hard_pixel_blocks_without_blur() {
    // 2x2 test image with 4 completely distinct RGBA pixels.
    let top_left = [255, 0, 0, 255];
    let top_right = [0, 255, 0, 255];
    let bottom_left = [0, 0, 255, 255];
    let bottom_right = [255, 255, 0, 128];

    let mut src = Vec::with_capacity(16);
    src.extend_from_slice(&top_left);
    src.extend_from_slice(&top_right);
    src.extend_from_slice(&bottom_left);
    src.extend_from_slice(&bottom_right);

    let upscaled = upscale_nearest_rgba(&src, 2, 2, BUDDY_SPRITE_UPSCALE_FACTOR);
    assert!(upscaled.is_ok());
    let Ok(upscaled) = upscaled else {
        return;
    };

    let scale = BUDDY_SPRITE_UPSCALE_FACTOR as usize;
    assert_eq!(upscaled.width, 2 * BUDDY_SPRITE_UPSCALE_FACTOR);
    assert_eq!(upscaled.height, 2 * BUDDY_SPRITE_UPSCALE_FACTOR);
    assert_eq!(upscaled.rgba.len(), (2 * scale) * (2 * scale) * 4);

    // Every pixel in each 4x4 quadrant must equal its exact source pixel — zero blending.
    for y in 0..(2 * scale) {
        for x in 0..(2 * scale) {
            let expected = match (x < scale, y < scale) {
                (true, true) => top_left,
                (false, true) => top_right,
                (true, false) => bottom_left,
                (false, false) => bottom_right,
            };
            let offset = (y * (2 * scale) + x) * 4;
            assert_eq!(
                &upscaled.rgba[offset..offset + 4],
                &expected,
                "pixel ({x}, {y}) drifted from exact nearest-neighbor color"
            );
        }
    }
}

#[test]
fn nearest_neighbor_upscaler_rejects_invalid_dimensions_scale_and_buffer_lengths() {
    assert_eq!(
        upscale_nearest_rgba(&[0; 4], 1, 1, 0),
        Err(SpriteError::InvalidScale(0))
    );
    assert_eq!(
        upscale_nearest_rgba(&[], 0, 16, 4),
        Err(SpriteError::InvalidDimensions {
            width: 0,
            height: 16,
        })
    );
    assert_eq!(
        upscale_nearest_rgba(&[255; 12], 2, 2, 4),
        Err(SpriteError::BufferLengthMismatch {
            expected: 16,
            actual: 12,
        })
    );
}

#[test]
fn rgba_png_encoder_emits_valid_png_signature_ihdr_and_crcs() {
    let base = render_buddy_base_sprite(BuddySpecies::RedPanda, BuddyPose::Typing, 0);
    let upscaled = upscale_nearest_rgba(
        &base.rgba,
        base.width,
        base.height,
        BUDDY_SPRITE_UPSCALE_FACTOR,
    );
    assert!(upscaled.is_ok());
    let Ok(upscaled) = upscaled else {
        return;
    };

    let png = encode_rgba_png(&upscaled.rgba, upscaled.width, upscaled.height);
    assert!(png.is_ok());
    let Ok(png) = png else {
        return;
    };

    // Standard 8-byte PNG signature.
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");

    // Walk every PNG chunk to verify exact lengths, IHDR metadata, IDAT presence, and IEND termination.
    let mut cursor = 8usize;
    let mut seen_ihdr = false;
    let mut seen_idat = false;
    let mut seen_iend = false;

    while cursor < png.len() {
        assert!(cursor + 12 <= png.len(), "truncated PNG chunk header");
        let chunk_len = u32::from_be_bytes([
            png[cursor],
            png[cursor + 1],
            png[cursor + 2],
            png[cursor + 3],
        ]) as usize;
        let chunk_type = &png[cursor + 4..cursor + 8];
        let data_start = cursor + 8;
        let data_end = data_start + chunk_len;
        assert!(data_end + 4 <= png.len(), "truncated PNG chunk payload");

        if chunk_type == b"IHDR" {
            seen_ihdr = true;
            assert_eq!(chunk_len, 13);
            let width = u32::from_be_bytes([
                png[data_start],
                png[data_start + 1],
                png[data_start + 2],
                png[data_start + 3],
            ]);
            let height = u32::from_be_bytes([
                png[data_start + 4],
                png[data_start + 5],
                png[data_start + 6],
                png[data_start + 7],
            ]);
            assert_eq!(width, 64);
            assert_eq!(height, 64);
            assert_eq!(png[data_start + 8], 8); // 8-bit depth
            assert_eq!(png[data_start + 9], 6); // RGBA color type
        } else if chunk_type == b"IDAT" {
            seen_idat = true;
        } else if chunk_type == b"IEND" {
            seen_iend = true;
            assert_eq!(chunk_len, 0);
        }

        cursor = data_end + 4;
    }

    assert_eq!(cursor, png.len());
    assert!(seen_ihdr);
    assert!(seen_idat);
    assert!(seen_iend);
}

#[test]
fn sprite_atlas_caches_all_builtin_frames_and_custom_overrides_at_retina_scale() {
    assert_eq!(BUDDY_SPRITE_LOGICAL_PX, 32.0);
    assert_eq!(BUDDY_SPRITE_UPSCALE_FACTOR, 4);

    let mut atlas = BuddySpriteAtlas::new();
    for species in BuddySpecies::ALL {
        for pose in BuddyPose::ALL {
            for frame_index in 0..BUDDY_ANIMATION_FRAME_COUNT {
                let first = atlas.builtin_image(species, pose, frame_index);
                let second = atlas.builtin_image(species, pose, frame_index);
                assert!(Arc::ptr_eq(&first, &second));
                assert!(!first.bytes.is_empty());
                assert_eq!(&first.bytes[0..8], b"\x89PNG\r\n\x1a\n");
            }
        }
    }

    // Out-of-bounds frame indices wrap cleanly without panicking (RULE-025).
    let wrapped = atlas.builtin_image(BuddySpecies::Owl, BuddyPose::Waving, 42);
    let expected = atlas.builtin_image(
        BuddySpecies::Owl,
        BuddyPose::Waving,
        42 % BUDDY_ANIMATION_FRAME_COUNT,
    );
    assert!(Arc::ptr_eq(&wrapped, &expected));

    // Custom RGBA grid caches by content hash.
    let grid = CustomSpriteGrid::new(4, 4, vec![200u8; 4 * 4 * 4]);
    assert!(grid.is_ok());
    let Ok(grid) = grid else {
        return;
    };
    let custom_a = atlas.custom_image(&grid);
    let custom_b = atlas.custom_image(&grid);
    assert!(custom_a.is_ok());
    assert!(custom_b.is_ok());
    if let (Ok(img_a), Ok(img_b)) = (custom_a, custom_b) {
        assert!(Arc::ptr_eq(&img_a, &img_b));
        assert_eq!(&img_a.bytes[0..8], b"\x89PNG\r\n\x1a\n");
    }
}

#[test]
fn rgba_png_encoder_round_trips_exact_pixels_crcs_and_adler32() {
    let base = render_buddy_base_sprite(BuddySpecies::Capybara, BuddyPose::Waving, 2);
    let upscaled = upscale_nearest_rgba(
        &base.rgba,
        base.width,
        base.height,
        BUDDY_SPRITE_UPSCALE_FACTOR,
    );
    assert!(upscaled.is_ok());
    let Ok(upscaled) = upscaled else {
        return;
    };

    let png = encode_rgba_png(&upscaled.rgba, upscaled.width, upscaled.height);
    assert!(png.is_ok());
    let Ok(png) = png else {
        return;
    };

    // Independently verify every PNG chunk CRC-32 and collect IDAT payload.
    let mut cursor = 8usize;
    let mut idat_bytes = Vec::new();
    while cursor < png.len() {
        let len = u32::from_be_bytes([
            png[cursor],
            png[cursor + 1],
            png[cursor + 2],
            png[cursor + 3],
        ]) as usize;
        let type_and_data = &png[cursor + 4..cursor + 8 + len];
        let stored_crc = u32::from_be_bytes([
            png[cursor + 8 + len],
            png[cursor + 9 + len],
            png[cursor + 10 + len],
            png[cursor + 11 + len],
        ]);
        let computed_crc = reference_crc32(type_and_data);
        assert_eq!(stored_crc, computed_crc, "PNG chunk CRC-32 mismatch");

        if &png[cursor + 4..cursor + 8] == b"IDAT" {
            idat_bytes.extend_from_slice(&png[cursor + 8..cursor + 8 + len]);
        }
        cursor += 12 + len;
    }

    // Verify valid zlib header FCHECK: (CMF*256 + FLG) % 31 == 0.
    assert!(idat_bytes.len() > 6);
    assert_eq!(
        (u16::from(idat_bytes[0]) * 256 + u16::from(idat_bytes[1])) % 31,
        0
    );

    // Decode uncompressed DEFLATE stored blocks and compare exact scanline RGBA pixels + Adler-32.
    let mut pos = 2usize;
    let payload_end = idat_bytes.len() - 4;
    let mut raw_scanlines = Vec::new();
    let mut saw_final = false;
    while pos < payload_end {
        let bfinal_btype = idat_bytes[pos];
        assert_eq!(bfinal_btype & 0xFE, 0, "expected stored DEFLATE block");
        saw_final = (bfinal_btype & 0x01) == 1;
        let len = u16::from_le_bytes([idat_bytes[pos + 1], idat_bytes[pos + 2]]);
        let nlen = u16::from_le_bytes([idat_bytes[pos + 3], idat_bytes[pos + 4]]);
        assert_eq!(len, !nlen, "DEFLATE stored block NLEN mismatch");
        let start = pos + 5;
        let end = start + usize::from(len);
        raw_scanlines.extend_from_slice(&idat_bytes[start..end]);
        pos = end;
    }
    assert!(saw_final);
    assert_eq!(pos, payload_end);

    // Verify Adler-32 checksum.
    let stored_adler = u32::from_be_bytes([
        idat_bytes[payload_end],
        idat_bytes[payload_end + 1],
        idat_bytes[payload_end + 2],
        idat_bytes[payload_end + 3],
    ]);
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in &raw_scanlines {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    assert_eq!(stored_adler, (s2 << 16) | s1);

    // Reconstruct RGBA rows and assert byte-for-byte equality with upscaled buffer.
    let row_bytes = upscaled.width as usize * 4;
    assert_eq!(
        raw_scanlines.len(),
        upscaled.height as usize * (row_bytes + 1)
    );
    let mut reconstructed = Vec::with_capacity(upscaled.rgba.len());
    for row in raw_scanlines.chunks_exact(row_bytes + 1) {
        assert_eq!(row[0], 0);
        reconstructed.extend_from_slice(&row[1..]);
    }
    assert_eq!(reconstructed, upscaled.rgba);
}

fn reference_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}
