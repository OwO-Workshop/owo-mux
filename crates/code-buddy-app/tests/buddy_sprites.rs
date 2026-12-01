use std::collections::HashSet;
use std::sync::Arc;

use code_buddy_app::buddy_sprites::{
    BUDDY_SPRITE_LOGICAL_PX, BUDDY_SPRITE_UPSCALE_FACTOR, BuddySpriteAtlas,
    MAX_CACHED_CUSTOM_SPRITES, MAX_UPSCALED_SPRITE_DIM, ROBOT_BACKGROUND_KEY_RGBA, SpriteError,
    decode_rgba_png, encode_rgba_png, render_buddy_base_sprite, upscale_nearest_rgba,
};
use code_buddy_core::{BUDDY_SPRITE_GRID_SIZE, BuddyPose, BuddySpecies, CustomSpriteGrid};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn renders_real_fitness_frenzy_sprites_for_every_species_pose_and_frame() -> TestResult {
    let expected_len = BUDDY_SPRITE_GRID_SIZE * BUDDY_SPRITE_GRID_SIZE * 4;
    let mut typing_frame_zero_by_species = HashSet::new();

    for species in BuddySpecies::ALL {
        let mut pose_frame_zeros = HashSet::new();
        for pose in BuddyPose::ALL {
            let mut frames_for_pose = HashSet::new();
            for frame_index in 0..species.frame_count() {
                let sprite = render_buddy_base_sprite(species, pose, frame_index)?;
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
                    opaque_pixels >= 64,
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
        "all {} Fitness Frenzy Buddy species must have distinct pixel art",
        BuddySpecies::ALL.len()
    );
    Ok(())
}

#[test]
fn lil_coach_keys_out_purple_backdrop_and_switches_between_idle_and_run_rows() -> TestResult {
    for pose in BuddyPose::ALL {
        for frame_index in 0..BuddySpecies::LilCoach.frame_count() {
            let sprite = render_buddy_base_sprite(BuddySpecies::LilCoach, pose, frame_index)?;
            let purple_pixels = sprite
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| **pixel == ROBOT_BACKGROUND_KEY_RGBA)
                .count();
            assert_eq!(
                purple_pixels, 0,
                "LilCoach {pose:?} frame {frame_index} leaked unkeyed purple backdrop pixels"
            );

            // Corners must be transparent (alpha 0).
            assert_eq!(sprite.rgba[3], 0);
        }
    }

    // Typing uses RUN row (y=35..54) while Snoozing uses IDLE row (y=11..30) — distinct silhouettes.
    let run_sprite = render_buddy_base_sprite(BuddySpecies::LilCoach, BuddyPose::Typing, 0)?;
    let idle_sprite = render_buddy_base_sprite(BuddySpecies::LilCoach, BuddyPose::Snoozing, 0)?;
    let run_mask: Vec<bool> = run_sprite
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| px[3] > 0)
        .collect();
    let idle_mask: Vec<bool> = idle_sprite
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| px[3] > 0)
        .collect();
    assert_ne!(
        run_mask, idle_mask,
        "LilCoach Typing (RUN) and Snoozing (IDLE) must come from distinct animation rows"
    );

    // 7-frame wrap continuity: frame 6 -> frame 0 must never stall on identical Alarmed/Waving frames.
    for pose in [BuddyPose::Waving, BuddyPose::Alarmed] {
        let last_frame = render_buddy_base_sprite(BuddySpecies::LilCoach, pose, 6)?;
        let first_frame = render_buddy_base_sprite(BuddySpecies::LilCoach, pose, 0)?;
        assert_ne!(
            last_frame.rgba, first_frame.rgba,
            "LilCoach {pose:?} stalled across the 6 -> 0 wrap boundary"
        );
    }
    Ok(())
}

#[test]
fn poses_composite_real_misc_markers_and_dim_snoozing_buddies() -> TestResult {
    let grid = BUDDY_SPRITE_GRID_SIZE;
    let typing = render_buddy_base_sprite(BuddySpecies::Mumbo, BuddyPose::Typing, 0)?;
    let waving = render_buddy_base_sprite(BuddySpecies::Mumbo, BuddyPose::Waving, 0)?;
    let snoozing = render_buddy_base_sprite(BuddySpecies::Mumbo, BuddyPose::Snoozing, 0)?;
    let alarmed = render_buddy_base_sprite(BuddySpecies::Mumbo, BuddyPose::Alarmed, 0)?;

    // Waving composites yellow mark__! from misc_sprite_sheet.png in top-right corner (x >= 26, y <= 15).
    let count_marker_yellow = |rgba: &[u8]| -> usize {
        let mut count = 0usize;
        for y in 0..=15 {
            for x in 26..grid {
                let off = (y * grid + x) * 4;
                let [r, g, b, a] = [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]];
                if a == 255 && r >= 190 && g >= 180 && b <= 80 {
                    count += 1;
                }
            }
        }
        count
    };
    assert_eq!(count_marker_yellow(&typing.rgba), 0);
    assert!(
        count_marker_yellow(&waving.rgba) >= 15,
        "Waving pose must composite real yellow mark__! pixels"
    );

    // Alarmed composites alert-red tinted mark__? from misc_sprite_sheet.png in top-right corner (x >= 20, y <= 14).
    let count_marker_red = |rgba: &[u8]| -> usize {
        let mut count = 0usize;
        for y in 0..=14 {
            for x in 20..grid {
                let off = (y * grid + x) * 4;
                let [r, g, b, a] = [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]];
                if a == 255 && r >= 170 && g <= 95 && b <= 95 {
                    count += 1;
                }
            }
        }
        count
    };
    assert_eq!(count_marker_red(&typing.rgba), 0);
    assert!(
        count_marker_red(&alarmed.rgba) >= 20,
        "Alarmed pose must composite real red-tinted mark__? pixels"
    );

    // Snoozing preserves silhouette of pets.png pets while dimming RGB luminance so active buddies stand out.
    let typing_luma: u64 = typing
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 0)
        .map(|px| u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2]))
        .sum();
    let snoozing_luma: u64 = snoozing
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 0)
        .map(|px| u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2]))
        .sum();
    assert!(
        snoozing_luma > 0 && snoozing_luma < typing_luma,
        "Snoozing sprite luminance ({snoozing_luma}) must remain visible yet dimmed below Typing ({typing_luma})"
    );
    let typing_mask: Vec<bool> = typing
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| px[3] > 0)
        .collect();
    let snoozing_mask: Vec<bool> = snoozing
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| px[3] > 0)
        .collect();
    assert_eq!(
        typing_mask, snoozing_mask,
        "Snoozing pets.png sprite must keep the exact same silhouette mask as Typing"
    );
    Ok(())
}

#[test]
fn png_decoder_rejects_corrupted_or_oversized_bytes_and_round_trips_encoded_rgba() -> TestResult {
    let invalid = decode_rgba_png(b"not a png");
    assert!(matches!(invalid, Err(SpriteError::PngDecode(_))));

    // Crafted IHDR claiming MAX_UPSCALED_SPRITE_DIM + 1 width must fail before allocating decode buffers (PROG-064).
    let oversized_dim = MAX_UPSCALED_SPRITE_DIM + 1;
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&oversized_dim.to_be_bytes());
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut crafted = Vec::new();
    crafted.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    crafted.extend_from_slice(&13u32.to_be_bytes());
    crafted.extend_from_slice(b"IHDR");
    crafted.extend_from_slice(&ihdr);
    let mut crc_input = Vec::with_capacity(17);
    crc_input.extend_from_slice(b"IHDR");
    crc_input.extend_from_slice(&ihdr);
    crafted.extend_from_slice(&reference_crc32(&crc_input).to_be_bytes());
    // Minimal IDAT chunk header so `png::Decoder::read_info` stops before pixel decode.
    crafted.extend_from_slice(&0u32.to_be_bytes());
    crafted.extend_from_slice(b"IDAT");
    crafted.extend_from_slice(&reference_crc32(b"IDAT").to_be_bytes());
    crafted.extend_from_slice(&0u32.to_be_bytes());
    crafted.extend_from_slice(b"IEND");
    crafted.extend_from_slice(&reference_crc32(b"IEND").to_be_bytes());
    assert_eq!(
        decode_rgba_png(&crafted),
        Err(SpriteError::InvalidDimensions {
            width: oversized_dim,
            height: 1,
        })
    );

    let base = render_buddy_base_sprite(BuddySpecies::Crypto, BuddyPose::Waving, 3)?;
    let encoded = encode_rgba_png(&base.rgba, base.width, base.height)?;
    let decoded = decode_rgba_png(&encoded)?;
    assert_eq!(decoded, base);
    Ok(())
}

#[test]
fn nearest_neighbor_upscaler_preserves_exact_hard_pixel_blocks_without_blur() -> TestResult {
    let top_left = [255, 0, 0, 255];
    let top_right = [0, 255, 0, 255];
    let bottom_left = [0, 0, 255, 255];
    let bottom_right = [255, 255, 0, 128];

    let mut src = Vec::with_capacity(16);
    src.extend_from_slice(&top_left);
    src.extend_from_slice(&top_right);
    src.extend_from_slice(&bottom_left);
    src.extend_from_slice(&bottom_right);

    let upscaled = upscale_nearest_rgba(&src, 2, 2, BUDDY_SPRITE_UPSCALE_FACTOR)?;
    let scale = BUDDY_SPRITE_UPSCALE_FACTOR as usize;
    assert_eq!(upscaled.width, 2 * BUDDY_SPRITE_UPSCALE_FACTOR);
    assert_eq!(upscaled.height, 2 * BUDDY_SPRITE_UPSCALE_FACTOR);
    assert_eq!(upscaled.rgba.len(), (2 * scale) * (2 * scale) * 4);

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
    Ok(())
}

#[test]
fn nearest_neighbor_upscaler_and_png_encoder_enforce_both_sides_of_boundaries() -> TestResult {
    assert_eq!(
        upscale_nearest_rgba(&[0; 4], 1, 1, 0),
        Err(SpriteError::InvalidScale(0))
    );
    assert_eq!(
        upscale_nearest_rgba(&[], 0, 16, 2),
        Err(SpriteError::InvalidDimensions {
            width: 0,
            height: 16,
        })
    );
    assert_eq!(
        upscale_nearest_rgba(&[255; 12], 2, 2, 2),
        Err(SpriteError::BufferLengthMismatch {
            expected: 16,
            actual: 12,
        })
    );

    // Two-sided MAX_UPSCALED_SPRITE_DIM boundary on upscaler (PROG-020).
    let passing_max = upscale_nearest_rgba(&[255; 4], 1, 1, MAX_UPSCALED_SPRITE_DIM)?;
    assert_eq!(passing_max.width, MAX_UPSCALED_SPRITE_DIM);
    assert_eq!(passing_max.height, MAX_UPSCALED_SPRITE_DIM);
    assert_eq!(
        upscale_nearest_rgba(&[255; 4], 1, 1, MAX_UPSCALED_SPRITE_DIM + 1),
        Err(SpriteError::InvalidDimensions {
            width: MAX_UPSCALED_SPRITE_DIM + 1,
            height: MAX_UPSCALED_SPRITE_DIM + 1,
        })
    );

    // PNG encoder error paths and upper boundary.
    assert_eq!(
        encode_rgba_png(&[], 0, 4),
        Err(SpriteError::InvalidDimensions {
            width: 0,
            height: 4,
        })
    );
    assert_eq!(
        encode_rgba_png(&[], MAX_UPSCALED_SPRITE_DIM + 1, 1),
        Err(SpriteError::InvalidDimensions {
            width: MAX_UPSCALED_SPRITE_DIM + 1,
            height: 1,
        })
    );
    assert_eq!(
        encode_rgba_png(&[0; 8], 2, 2),
        Err(SpriteError::BufferLengthMismatch {
            expected: 16,
            actual: 8,
        })
    );
    let max_row_png = encode_rgba_png(
        &vec![99u8; MAX_UPSCALED_SPRITE_DIM as usize * 4],
        MAX_UPSCALED_SPRITE_DIM,
        1,
    )?;
    assert_eq!(&max_row_png[0..8], b"\x89PNG\r\n\x1a\n");
    Ok(())
}

#[test]
fn rgba_png_encoder_round_trips_single_block_and_multi_block_deflate_with_exact_crcs() -> TestResult
{
    // 1. Single DEFLATE block (64x64 = 16,448 scanline bytes).
    let base = render_buddy_base_sprite(BuddySpecies::Shiney, BuddyPose::Waving, 2)?;
    let upscaled_64 = upscale_nearest_rgba(
        &base.rgba,
        base.width,
        base.height,
        BUDDY_SPRITE_UPSCALE_FACTOR,
    )?;
    assert_eq!(upscaled_64.width, 64);
    assert_eq!(upscaled_64.height, 64);
    verify_png_round_trip(&upscaled_64.rgba, upscaled_64.width, upscaled_64.height, 1)?;

    // 2. Multi-block stored DEFLATE (128x128 = 65,664 scanline bytes > 65,535 -> 2 stored blocks).
    let width_128 = 128u32;
    let height_128 = 128u32;
    let mut pattern = Vec::with_capacity((width_128 * height_128 * 4) as usize);
    for idx in 0..(width_128 * height_128) {
        pattern.push((idx & 0xFF) as u8);
        pattern.push(((idx >> 3) & 0xFF) as u8);
        pattern.push(((idx >> 7) & 0xFF) as u8);
        pattern.push(255);
    }
    verify_png_round_trip(&pattern, width_128, height_128, 2)?;
    Ok(())
}

#[test]
fn sprite_atlas_caches_lazily_warms_once_and_evicts_custom_sprites_fifo() -> TestResult {
    assert_eq!(BUDDY_SPRITE_LOGICAL_PX, 32.0);
    assert_eq!(BUDDY_SPRITE_UPSCALE_FACTOR, 2);

    let mut atlas = BuddySpriteAtlas::new();
    for species in BuddySpecies::ALL {
        for pose in BuddyPose::ALL {
            let warmed = atlas.take_pose_frames_to_warm(species, pose)?;
            let warmed_frames = warmed.ok_or("expected initial warm frames")?;
            assert_eq!(warmed_frames.len(), species.frame_count());
            // Second warm call is a no-op (prevents redundant per-render asset lookups).
            assert!(atlas.take_pose_frames_to_warm(species, pose)?.is_none());

            for frame_index in 0..species.frame_count() {
                let first = atlas.builtin_image(species, pose, frame_index)?;
                let second = atlas.builtin_image(species, pose, frame_index)?;
                assert!(Arc::ptr_eq(&first, &second));
                assert!(!first.bytes.is_empty());
                assert_eq!(&first.bytes[0..8], b"\x89PNG\r\n\x1a\n");
            }
        }
    }

    // Out-of-bounds frame indices wrap cleanly per species frame_count without panicking (RULE-025).
    let wrapped_robot = atlas.builtin_image(BuddySpecies::LilCoach, BuddyPose::Waving, 42)?;
    let expected_robot = atlas.builtin_image(
        BuddySpecies::LilCoach,
        BuddyPose::Waving,
        42 % BuddySpecies::LilCoach.frame_count(),
    )?;
    assert!(Arc::ptr_eq(&wrapped_robot, &expected_robot));

    let wrapped_pet = atlas.builtin_image(BuddySpecies::Diamond, BuddyPose::Typing, 42)?;
    let expected_pet = atlas.builtin_image(
        BuddySpecies::Diamond,
        BuddyPose::Typing,
        42 % BuddySpecies::Diamond.frame_count(),
    )?;
    assert!(Arc::ptr_eq(&wrapped_pet, &expected_pet));

    // Custom RGBA grid caches by content hash and evicts FIFO past MAX_CACHED_CUSTOM_SPRITES.
    let first_grid = CustomSpriteGrid::new(4, 4, vec![1u8; 4 * 4 * 4])?;
    let first_img = atlas.custom_image(&first_grid)?;
    let first_img_again = atlas.custom_image(&first_grid)?;
    assert!(Arc::ptr_eq(&first_img, &first_img_again));
    assert!(atlas.drain_evicted_custom_images().is_empty());

    for seed in 2..=(MAX_CACHED_CUSTOM_SPRITES as u8 + 1) {
        let grid = CustomSpriteGrid::new(4, 4, vec![seed; 4 * 4 * 4])?;
        let _ = atlas.custom_image(&grid)?;
    }

    let evicted = atlas.drain_evicted_custom_images();
    assert_eq!(evicted.len(), 1);
    assert!(Arc::ptr_eq(&evicted[0], &first_img));
    assert!(atlas.drain_evicted_custom_images().is_empty());
    Ok(())
}

fn verify_png_round_trip(
    expected_rgba: &[u8],
    expected_width: u32,
    expected_height: u32,
    expected_deflate_blocks: usize,
) -> TestResult {
    let png = encode_rgba_png(expected_rgba, expected_width, expected_height)?;
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");

    let mut cursor = 8usize;
    let mut seen_ihdr = false;
    let mut seen_iend = false;
    let mut idat_bytes = Vec::new();

    while cursor < png.len() {
        assert!(cursor + 12 <= png.len(), "truncated PNG chunk header");
        let len = u32::from_be_bytes([
            png[cursor],
            png[cursor + 1],
            png[cursor + 2],
            png[cursor + 3],
        ]) as usize;
        let chunk_type = &png[cursor + 4..cursor + 8];
        let data_start = cursor + 8;
        let data_end = data_start + len;
        assert!(data_end + 4 <= png.len(), "truncated PNG chunk payload");

        let stored_crc = u32::from_be_bytes([
            png[data_end],
            png[data_end + 1],
            png[data_end + 2],
            png[data_end + 3],
        ]);
        assert_eq!(
            stored_crc,
            reference_crc32(&png[cursor + 4..data_end]),
            "PNG chunk CRC-32 mismatch"
        );

        if chunk_type == b"IHDR" {
            seen_ihdr = true;
            assert_eq!(len, 13);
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
            assert_eq!(width, expected_width);
            assert_eq!(height, expected_height);
            assert_eq!(png[data_start + 8], 8);
            assert_eq!(png[data_start + 9], 6);
        } else if chunk_type == b"IDAT" {
            idat_bytes.extend_from_slice(&png[data_start..data_end]);
        } else if chunk_type == b"IEND" {
            seen_iend = true;
            assert_eq!(len, 0);
        }

        cursor = data_end + 4;
    }

    assert_eq!(cursor, png.len());
    assert!(seen_ihdr);
    assert!(seen_iend);
    assert!(idat_bytes.len() > 6);
    assert_eq!(
        (u16::from(idat_bytes[0]) * 256 + u16::from(idat_bytes[1])) % 31,
        0
    );

    let mut pos = 2usize;
    let payload_end = idat_bytes.len() - 4;
    let mut raw_scanlines = Vec::new();
    let mut saw_final = false;
    let mut block_count = 0usize;

    while pos < payload_end {
        assert!(!saw_final, "encountered extra DEFLATE block after BFINAL=1");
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
        block_count += 1;
    }

    assert!(saw_final);
    assert_eq!(pos, payload_end);
    assert_eq!(block_count, expected_deflate_blocks);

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

    let row_bytes = expected_width as usize * 4;
    assert_eq!(
        raw_scanlines.len(),
        expected_height as usize * (row_bytes + 1)
    );
    let mut reconstructed = Vec::with_capacity(expected_rgba.len());
    for row in raw_scanlines.chunks_exact(row_bytes + 1) {
        assert_eq!(row[0], 0);
        reconstructed.extend_from_slice(&row[1..]);
    }
    assert_eq!(reconstructed, expected_rgba);
    Ok(())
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
