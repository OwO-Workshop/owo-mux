use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use gpui::{DevicePixels, size};
use owo_mux_app::buddy_sprites::{
    BUDDY_SPRITE_LOGICAL_PX, BUDDY_SPRITE_UPSCALE_FACTOR, BuddySpriteAtlas,
    MAX_CACHED_CUSTOM_SPRITES, MAX_UPSCALED_SPRITE_DIM, SpriteError, build_render_image_from_rgba,
    decode_pack_strip_png, decode_rgba_png, render_buddy_base_sprite, upscale_nearest_rgba,
};
use owo_mux_app::standard_pack::{
    OWO_MARKER_CELL_DIM, OWO_MARKER_COUNT, OWO_MARKERS_HEIGHT, OWO_MARKERS_WIDTH, OWO_SHEET_HEIGHT,
    OWO_SHEET_WIDTH, OWO_SNOOZING_LUMA_SCALE, STANDARD_SPRITE_PIXEL_DIM, render_marker_rgba,
};
use owo_mux_core::{
    BUDDY_SPRITE_GRID_SIZE, BuddyPose, BuddySpecies, CustomSpriteGrid, STANDARD_BUDDY_FRAME_COUNT,
    StandardBuddy, parse_json,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Uniformly dims an RGB triplet by `OWO_SNOOZING_LUMA_SCALE` matching `generate_owo_buddies.py`.
fn expected_snoozing_rgb(rgb: [u8; 3]) -> [u8; 3] {
    [
        (f32::from(rgb[0]) * OWO_SNOOZING_LUMA_SCALE)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(rgb[1]) * OWO_SNOOZING_LUMA_SCALE)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(rgb[2]) * OWO_SNOOZING_LUMA_SCALE)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

#[test]
fn renders_all_16_owo_buddies_with_strict_2_color_invariant_and_4x_logical_blocks() -> TestResult {
    assert_eq!(StandardBuddy::ALL.len(), 16);
    assert_eq!(BUDDY_SPRITE_GRID_SIZE, 16);
    assert_eq!(BUDDY_SPRITE_UPSCALE_FACTOR, 4);
    assert_eq!(STANDARD_SPRITE_PIXEL_DIM, 64);
    assert_eq!(OWO_SHEET_WIDTH, 512);
    assert_eq!(OWO_SHEET_HEIGHT, 4096);

    let dim = STANDARD_SPRITE_PIXEL_DIM as usize;
    let scale = BUDDY_SPRITE_UPSCALE_FACTOR as usize;
    let expected_len = dim * dim * 4;
    let mut typing_frame_zero_by_species = HashSet::new();
    let mut total_frames = 0usize;

    for species in BuddySpecies::ALL {
        let mut pose_frame_zeros = HashSet::new();
        let full_sig = species.signature_rgb();
        let full_white = [255u8, 255, 255];
        let dim_sig = expected_snoozing_rgb(full_sig);
        let dim_white = expected_snoozing_rgb(full_white);

        for pose in BuddyPose::ALL {
            let expected_colors: HashSet<[u8; 3]> = if pose == BuddyPose::Snoozing {
                HashSet::from([dim_sig, dim_white])
            } else {
                HashSet::from([full_sig, full_white])
            };

            let mut frames_for_pose = HashSet::new();
            for frame_index in 0..species.frame_count() {
                let sprite = render_buddy_base_sprite(species, pose, frame_index)?;
                assert_eq!(sprite.width, STANDARD_SPRITE_PIXEL_DIM);
                assert_eq!(sprite.height, STANDARD_SPRITE_PIXEL_DIM);
                assert_eq!(sprite.rgba.len(), expected_len);
                total_frames += 1;

                let mut opaque_pixels = 0usize;
                let mut observed_colors = HashSet::new();
                for px in sprite.rgba.as_chunks::<4>().0 {
                    assert!(
                        px[3] == 0 || px[3] == 255,
                        "{species:?} {pose:?} frame {frame_index} had semi-transparent alpha {}",
                        px[3]
                    );
                    if px[3] == 255 {
                        opaque_pixels += 1;
                        observed_colors.insert([px[0], px[1], px[2]]);
                    }
                }
                assert!(
                    opaque_pixels >= 256,
                    "{species:?} {pose:?} frame {frame_index} had too few visible pixels ({opaque_pixels})"
                );
                assert_eq!(
                    observed_colors, expected_colors,
                    "{species:?} {pose:?} frame {frame_index} violated strict 2-color invariant"
                );

                for ly in 0..BUDDY_SPRITE_GRID_SIZE {
                    for lx in 0..BUDDY_SPRITE_GRID_SIZE {
                        let base_off = ((ly * scale) * dim + (lx * scale)) * 4;
                        let block_px = &sprite.rgba[base_off..base_off + 4];
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let off = ((ly * scale + dy) * dim + (lx * scale + dx)) * 4;
                                assert_eq!(
                                    &sprite.rgba[off..off + 4],
                                    block_px,
                                    "{species:?} {pose:?} frame {frame_index} logical pixel ({lx},{ly}) was not a crisp 4x4 block"
                                );
                            }
                        }
                    }
                }

                if frame_index == 0 {
                    pose_frame_zeros.insert(sprite.rgba.clone());
                    if pose == BuddyPose::Typing {
                        typing_frame_zero_by_species.insert(sprite.rgba.clone());
                    }
                }
                frames_for_pose.insert(sprite.rgba);
            }

            assert!(
                frames_for_pose.len() >= 3,
                "{species:?} {pose:?} must animate across frames (saw only {} unique frames)",
                frames_for_pose.len()
            );
        }

        assert_eq!(
            pose_frame_zeros.len(),
            BuddyPose::ALL.len(),
            "{species:?} must visually distinguish all 4 poses"
        );
    }

    assert_eq!(total_frames, 512, "expected 16 x 4 x 8 = 512 Retina frames");
    assert_eq!(
        typing_frame_zero_by_species.len(),
        StandardBuddy::ALL.len(),
        "all 16 OwOStandard characters must have distinct pixel art"
    );
    Ok(())
}

#[test]
fn markers_strip_and_all_16_svg_masters_match_owo_spec_manifest_v2_1() -> TestResult {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(
        !manifest_dir.join("assets/owo-buddies").exists(),
        "duplicated crates/owo-mux-app/assets/owo-buddies/ must not exist; use .owo-spec/assets/owo-buddies/"
    );

    let spec_buddies_dir = manifest_dir.join("../../.owo-spec/assets/owo-buddies");
    let manifest_raw = fs::read_to_string(spec_buddies_dir.join("owo-buddies.json"))?;
    let manifest = parse_json(&manifest_raw)?;
    let root = manifest
        .as_object()
        .ok_or("owo-buddies.json root must be an object")?;
    assert_eq!(
        root.get("schemaVersion").and_then(|v| v.as_str()),
        Some("2.1.0")
    );

    let sheet_obj = root
        .get("sheet")
        .and_then(|v| v.as_object())
        .ok_or("missing sheet metadata in owo-buddies.json")?;
    assert_eq!(
        sheet_obj.get("width").and_then(|v| v.as_i64()),
        Some(i64::from(OWO_SHEET_WIDTH))
    );
    assert_eq!(
        sheet_obj.get("height").and_then(|v| v.as_i64()),
        Some(i64::from(OWO_SHEET_HEIGHT))
    );
    assert_eq!(
        sheet_obj.get("columns").and_then(|v| v.as_i64()),
        Some(STANDARD_BUDDY_FRAME_COUNT as i64)
    );
    assert_eq!(
        sheet_obj.get("rows").and_then(|v| v.as_i64()),
        Some((StandardBuddy::ALL.len() * BuddyPose::ALL.len()) as i64)
    );

    let markers_obj = root
        .get("markers")
        .and_then(|v| v.as_object())
        .ok_or("missing markers metadata in owo-buddies.json")?;
    assert_eq!(
        markers_obj.get("width").and_then(|v| v.as_i64()),
        Some(i64::from(OWO_MARKERS_WIDTH))
    );
    assert_eq!(
        markers_obj.get("height").and_then(|v| v.as_i64()),
        Some(i64::from(OWO_MARKERS_HEIGHT))
    );
    let marker_items = markers_obj
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or("missing markers.items array")?;
    assert_eq!(marker_items.len(), OWO_MARKER_COUNT);

    for marker_index in 0..OWO_MARKER_COUNT {
        let marker = render_marker_rgba(marker_index)?;
        assert_eq!(marker.width, OWO_MARKER_CELL_DIM);
        assert_eq!(marker.height, OWO_MARKER_CELL_DIM);
        assert_eq!(
            marker.rgba.len(),
            (OWO_MARKER_CELL_DIM * OWO_MARKER_CELL_DIM * 4) as usize
        );
        let mut opaque_colors = HashSet::new();
        for px in marker.rgba.as_chunks::<4>().0 {
            assert!(px[3] == 0 || px[3] == 255);
            if px[3] == 255 {
                opaque_colors.insert([px[0], px[1], px[2]]);
            }
        }
        assert!(
            !opaque_colors.is_empty() && opaque_colors.len() <= 2,
            "marker {marker_index} must use 1..=2 opaque colors, got {opaque_colors:?}"
        );
    }
    assert!(matches!(
        render_marker_rgba(OWO_MARKER_COUNT),
        Err(SpriteError::InvalidDimensions { .. })
    ));

    let characters = root
        .get("characters")
        .and_then(|v| v.as_array())
        .ok_or("missing characters array in owo-buddies.json")?;
    assert_eq!(characters.len(), StandardBuddy::ALL.len());

    let svg_dir = spec_buddies_dir.join("svg");
    let svg_file_count = fs::read_dir(&svg_dir)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("svg"))
        .count();
    assert_eq!(
        svg_file_count,
        StandardBuddy::ALL.len(),
        "expected exactly 16 SVG masters under .owo-spec/assets/owo-buddies/svg/"
    );

    for (idx, buddy) in StandardBuddy::ALL.iter().enumerate() {
        let entry = characters[idx]
            .as_object()
            .ok_or("character manifest entry must be an object")?;
        let sig = buddy.signature_rgb();
        let expected_sig_hex = format!("#{:02X}{:02X}{:02X}", sig[0], sig[1], sig[2]);
        let expected_svg_rel = format!("svg/{}.svg", buddy.slug());

        assert_eq!(
            entry.get("index").and_then(|v| v.as_i64()),
            Some(idx as i64)
        );
        assert_eq!(
            entry.get("slug").and_then(|v| v.as_str()),
            Some(buddy.slug())
        );
        assert_eq!(
            entry.get("label").and_then(|v| v.as_str()),
            Some(buddy.label())
        );
        assert_eq!(
            entry.get("colorHex").and_then(|v| v.as_str()),
            Some(expected_sig_hex.as_str())
        );
        assert_eq!(
            entry.get("svgPath").and_then(|v| v.as_str()),
            Some(expected_svg_rel.as_str())
        );
        assert_eq!(
            entry.get("sheetRowOffset").and_then(|v| v.as_i64()),
            Some((idx * BuddyPose::ALL.len()) as i64)
        );
        assert_eq!(
            entry.get("sheetYOffsetPx").and_then(|v| v.as_i64()),
            Some((idx * BuddyPose::ALL.len() * STANDARD_SPRITE_PIXEL_DIM as usize) as i64)
        );

        let svg_path = spec_buddies_dir.join(&expected_svg_rel);
        let svg = fs::read_to_string(&svg_path)?;
        assert!(
            svg.contains("viewBox=\"0 0 16 16\""),
            "{} must declare viewBox=\"0 0 16 16\"",
            svg_path.display()
        );
        assert!(
            svg.contains("shape-rendering=\"crispEdges\""),
            "{} must declare shape-rendering=\"crispEdges\"",
            svg_path.display()
        );

        let mut fills = HashSet::new();
        let mut cursor = svg.as_str();
        while let Some(pos) = cursor.find("fill=\"") {
            let rest = &cursor[pos + 6..];
            let Some(end) = rest.find('"') else {
                break;
            };
            fills.insert(rest[..end].to_ascii_uppercase());
            cursor = &rest[end + 1..];
        }
        let expected_fills = HashSet::from([expected_sig_hex, "#FFFFFF".to_string()]);
        assert_eq!(
            fills,
            expected_fills,
            "{} must use strictly 2 fill colors",
            svg_path.display()
        );
    }
    Ok(())
}

#[test]
fn poses_dim_snoozing_luminance_and_render_floating_badges_on_waving_snoozing_alarmed() -> TestResult
{
    let typing = render_buddy_base_sprite(StandardBuddy::Pincer, BuddyPose::Typing, 0)?;
    let typing_blink = render_buddy_base_sprite(StandardBuddy::Pincer, BuddyPose::Typing, 6)?;
    let waving = render_buddy_base_sprite(StandardBuddy::Pincer, BuddyPose::Waving, 1)?;
    let snoozing = render_buddy_base_sprite(StandardBuddy::Pincer, BuddyPose::Snoozing, 0)?;
    let alarmed_0 = render_buddy_base_sprite(StandardBuddy::Pincer, BuddyPose::Alarmed, 0)?;
    let alarmed_1 = render_buddy_base_sprite(StandardBuddy::Pincer, BuddyPose::Alarmed, 1)?;

    assert_ne!(typing.rgba, typing_blink.rgba, "Typing frame 6 must blink");
    assert_ne!(
        alarmed_0.rgba, alarmed_1.rgba,
        "Alarmed must shake between frames 0 and 1"
    );
    assert_ne!(typing.rgba, waving.rgba);

    let mean_luma = |rgba: &[u8]| -> f64 {
        let mut sum = 0u64;
        let mut count = 0u64;
        for px in rgba.as_chunks::<4>().0 {
            if px[3] == 255 {
                sum += u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2]);
                count += 1;
            }
        }
        sum as f64 / count.max(1) as f64
    };
    let typing_luma = mean_luma(&typing.rgba);
    let snoozing_luma = mean_luma(&snoozing.rgba);
    assert!(
        snoozing_luma > 0.0 && snoozing_luma < typing_luma * 0.75,
        "Snoozing sprite mean luminance ({snoozing_luma:.1}) must be dimmed ~62% below Typing ({typing_luma:.1})"
    );
    Ok(())
}

#[test]
fn png_decoder_rejects_corrupted_and_oversized_bytes() -> TestResult {
    let invalid = decode_rgba_png(b"not a png");
    assert!(matches!(invalid, Err(SpriteError::PngDecode(_))));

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
fn nearest_neighbor_upscaler_and_bgra_render_image_enforce_both_sides_of_boundaries() -> TestResult
{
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

    assert_eq!(
        build_render_image_from_rgba(&[], 0, 4, 1).err(),
        Some(SpriteError::InvalidDimensions {
            width: 0,
            height: 4,
        })
    );
    assert_eq!(
        build_render_image_from_rgba(&[0; 4], 1, 1, 0).err(),
        Some(SpriteError::InvalidScale(0))
    );
    assert_eq!(
        build_render_image_from_rgba(&[0; 4], 1, 1, MAX_UPSCALED_SPRITE_DIM + 1).err(),
        Some(SpriteError::InvalidDimensions {
            width: MAX_UPSCALED_SPRITE_DIM + 1,
            height: MAX_UPSCALED_SPRITE_DIM + 1,
        })
    );
    assert_eq!(
        build_render_image_from_rgba(&[0; 8], 2, 2, 1).err(),
        Some(SpriteError::BufferLengthMismatch {
            expected: 16,
            actual: 8,
        })
    );
    let max_row_image = build_render_image_from_rgba(
        &vec![99u8; MAX_UPSCALED_SPRITE_DIM as usize * 4],
        MAX_UPSCALED_SPRITE_DIM,
        1,
        1,
    )?;
    assert_eq!(
        max_row_image.size(0),
        size(
            DevicePixels(MAX_UPSCALED_SPRITE_DIM as i32),
            DevicePixels(1)
        )
    );
    Ok(())
}

#[test]
fn direct_bgra_render_image_swizzles_rb_channels_and_upscales_nearest_neighbor() -> TestResult {
    let src_rgba = [
        0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x80, 0x44, 0x55, 0x66, 0xEE, 0x77, 0x88, 0x99,
        0x00,
    ];
    let img = build_render_image_from_rgba(&src_rgba, 2, 2, 2)?;
    assert_eq!(img.frame_count(), 1);
    assert_eq!(img.size(0), size(DevicePixels(4), DevicePixels(4)));
    let bytes = img.as_bytes(0).ok_or("missing BGRA frame bytes")?;
    assert_eq!(bytes.len(), 4 * 4 * 4);
    for y in 0..4usize {
        for x in 0..4usize {
            let expected_bgra = match (x < 2, y < 2) {
                (true, true) => [0x33, 0x22, 0x11, 0xFF],
                (false, true) => [0xCC, 0xBB, 0xAA, 0x80],
                (true, false) => [0x66, 0x55, 0x44, 0xEE],
                (false, false) => [0x99, 0x88, 0x77, 0x00],
            };
            let off = (y * 4 + x) * 4;
            assert_eq!(&bytes[off..off + 4], &expected_bgra);
        }
    }

    let dim = 128u32;
    let mut pattern = Vec::with_capacity((dim * dim * 4) as usize);
    for idx in 0..(dim * dim) {
        pattern.push((idx & 0xFF) as u8);
        pattern.push(((idx >> 3) & 0xFF) as u8);
        pattern.push(((idx >> 7) & 0xFF) as u8);
        pattern.push(255);
    }
    let img_128 = build_render_image_from_rgba(&pattern, dim, dim, 1)?;
    assert_eq!(
        img_128.size(0),
        size(DevicePixels(dim as i32), DevicePixels(dim as i32))
    );
    let bgra_128 = img_128.as_bytes(0).ok_or("missing 128x128 BGRA bytes")?;
    assert_eq!(bgra_128.len(), pattern.len());
    for (src_px, dst_px) in pattern
        .as_chunks::<4>()
        .0
        .iter()
        .zip(bgra_128.as_chunks::<4>().0.iter())
    {
        assert_eq!(*dst_px, [src_px[2], src_px[1], src_px[0], src_px[3]]);
    }
    Ok(())
}

#[test]
fn sprite_atlas_caches_lazily_warms_once_and_evicts_custom_sprites_lru() -> TestResult {
    assert_eq!(BUDDY_SPRITE_LOGICAL_PX, 32.0);
    assert_eq!(BUDDY_SPRITE_UPSCALE_FACTOR, 4);

    let mut atlas = BuddySpriteAtlas::new();
    for species in BuddySpecies::ALL {
        for pose in BuddyPose::ALL {
            let warmed = atlas.take_pose_frames_to_warm(species, pose)?;
            let warmed_frames = warmed.ok_or("expected initial warm frames")?;
            assert_eq!(warmed_frames.len(), STANDARD_BUDDY_FRAME_COUNT);
            assert!(atlas.take_pose_frames_to_warm(species, pose)?.is_none());

            for frame_index in 0..species.frame_count() {
                let first = atlas.builtin_image(species, pose, frame_index)?;
                let second = atlas.builtin_image(species, pose, frame_index)?;
                assert!(Arc::ptr_eq(&first, &second));
                assert_eq!(first.frame_count(), 1);
                assert_eq!(first.size(0), size(DevicePixels(64), DevicePixels(64)));
                assert_eq!(first.as_bytes(0).map(<[u8]>::len), Some(64 * 64 * 4));
            }
        }
    }

    let wrapped = atlas.builtin_image(BuddySpecies::Pincer, BuddyPose::Waving, 42)?;
    let expected = atlas.builtin_image(
        BuddySpecies::Pincer,
        BuddyPose::Waving,
        42 % BuddySpecies::Pincer.frame_count(),
    )?;
    assert!(Arc::ptr_eq(&wrapped, &expected));

    let first_grid = CustomSpriteGrid::new(4, 4, vec![1u8; 4 * 4 * 4])?;
    let second_grid = CustomSpriteGrid::new(4, 4, vec![2u8; 4 * 4 * 4])?;
    let first_img = atlas.custom_image(&first_grid)?;
    let second_img = atlas.custom_image(&second_grid)?;
    let first_img_again = atlas.custom_image(&first_grid)?;
    assert!(Arc::ptr_eq(&first_img, &first_img_again));
    drop(first_img_again);
    assert!(atlas.drain_droppable_custom_images().is_empty());

    for seed in 3..=(MAX_CACHED_CUSTOM_SPRITES as u8 + 1) {
        let grid = CustomSpriteGrid::new(4, 4, vec![seed; 4 * 4 * 4])?;
        let _ = atlas.custom_image(&grid)?;
    }

    assert!(
        atlas.drain_droppable_custom_images().is_empty(),
        "evicted custom image must not be drained while an external render-tree Arc still holds it"
    );
    let second_ptr = Arc::as_ptr(&second_img);
    drop(second_img);

    let evicted = atlas.drain_droppable_custom_images();
    assert_eq!(evicted.len(), 1);
    assert_eq!(
        Arc::as_ptr(&evicted[0]),
        second_ptr,
        "LRU recency refresh on first_grid must evict second_grid first"
    );
    assert!(atlas.drain_droppable_custom_images().is_empty());

    let first_still_cached = atlas.custom_image(&first_grid)?;
    assert!(Arc::ptr_eq(&first_still_cached, &first_img));
    Ok(())
}

#[test]
fn local_pack_synthetic_png_strip_decodes_chroma_keys_slices_and_renders_in_atlas() -> TestResult {
    let dir = std::env::temp_dir().join(format!(
        "owo-mux-local-pack-png-test-{}",
        std::process::id()
    ));
    let pack_dir = dir.join("packs/retro-pack");
    fs::create_dir_all(pack_dir.join("strips"))?;

    let frame_w: u32 = 8;
    let frame_h: u32 = 8;
    let frames_per_pose: u32 = 4;
    let sheet_w = frame_w * frames_per_pose;
    let sheet_h = frame_h * 4;
    let mut rgba = vec![0u8; (sheet_w * sheet_h * 4) as usize];
    for row in 0..4u32 {
        for frame in 0..frames_per_pose {
            let accent = [
                ((row + 1) * 50) as u8,
                ((frame + 1) * 55) as u8,
                200u8,
                255u8,
            ];
            for py in 0..frame_h {
                for px in 0..frame_w {
                    let x = frame * frame_w + px;
                    let y = row * frame_h + py;
                    let idx = ((y * sheet_w + x) * 4) as usize;
                    if px == 0 || py == 0 {
                        rgba[idx..idx + 4].copy_from_slice(&[255, 0, 255, 255]);
                    } else {
                        rgba[idx..idx + 4].copy_from_slice(&accent);
                    }
                }
            }
        }
    }

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, sheet_w, sheet_h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgba)?;
    }
    fs::write(pack_dir.join("strips/demo-pal.png"), &png_bytes)?;
    fs::write(
        pack_dir.join("pack.json"),
        r#"{
  "version": 1,
  "id": "retro-pack",
  "label": "Retro Pack",
  "hidden": true,
  "chroma_key_rgb": [255, 0, 255],
  "characters": [
    {
      "id": "demo-pal",
      "label": "Demo Pal",
      "strip_png": "strips/demo-pal.png",
      "frame_width": 8,
      "frame_height": 8,
      "frames_per_pose": 4
    }
  ]
}"#,
    )?;

    let registry = owo_mux_core::AssetRegistry::load_from_dir(&dir)?;
    assert!(registry.visible_packs(false).is_empty());
    let unlocked = registry.visible_packs(true);
    assert_eq!(unlocked.len(), 1);

    let pack = unlocked[0].to_pack(decode_pack_strip_png)?;
    assert_eq!(pack.characters().len(), 1);
    let character = &pack.characters()[0];
    assert_eq!(character.frames_for_pose(BuddyPose::Typing).len(), 4);
    assert_eq!(character.frames_for_pose(BuddyPose::Waving).len(), 4);
    assert_eq!(character.frames_for_pose(BuddyPose::Snoozing).len(), 4);
    assert_eq!(character.frames_for_pose(BuddyPose::Alarmed).len(), 4);

    let frame0 = character
        .preview_frame_at(BuddyPose::Typing, 0)
        .ok_or("missing frame 0")?;
    assert_eq!(&frame0.rgba()[0..4], &[0, 0, 0, 0]);
    let inner_idx = ((frame_w + 1) * 4) as usize;
    assert_eq!(
        &frame0.rgba()[inner_idx..inner_idx + 4],
        &[50, 55, 200, 255]
    );

    let mut atlas = BuddySpriteAtlas::new();
    let render_img = atlas.custom_image(frame0)?;
    assert_eq!(render_img.size(0), size(DevicePixels(64), DevicePixels(64)));

    let _ = fs::remove_dir_all(&dir);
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
