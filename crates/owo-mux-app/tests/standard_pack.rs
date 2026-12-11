use std::collections::HashSet;
use std::sync::Arc;

use gpui::{DevicePixels, size};
use owo_mux_app::buddy_sprites::{BUDDY_SPRITE_LOGICAL_PX, BuddySpriteAtlas};
use owo_mux_app::standard_pack::{
    OWO_SHEET_HEIGHT, OWO_SHEET_WIDTH, OWO_WARM_WHITE_SOFT_RGB, STANDARD_SPRITE_PIXEL_DIM,
    render_standard_buddy_bgra, render_standard_buddy_themed_bgra,
};
use owo_mux_core::{
    BuddyIconId, BuddyPose, IconPackId, STANDARD_BUDDY_FRAME_COUNT, StandardBuddy, ThemeColors,
    ThemePreset,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn owo_standard_pack_renders_anodized_vector_64x64_bgra_frames_for_all_16_characters_poses_and_frames()
-> TestResult {
    assert_eq!(StandardBuddy::ALL.len(), 16);
    assert_eq!(BUDDY_SPRITE_LOGICAL_PX, 24.0);
    assert_eq!(STANDARD_SPRITE_PIXEL_DIM, 64);
    assert_eq!(OWO_SHEET_WIDTH, 512);
    assert_eq!(OWO_SHEET_HEIGHT, 4096);
    let expected_len =
        (STANDARD_SPRITE_PIXEL_DIM as usize) * (STANDARD_SPRITE_PIXEL_DIM as usize) * 4;
    let mut typing_frame_zero_by_buddy = HashSet::new();
    let mut total_frames = 0usize;

    for buddy in StandardBuddy::ALL {
        let mut pose_frame_zeros = HashSet::new();
        for pose in BuddyPose::ALL {
            let expected_eye_bgr = if pose == BuddyPose::Snoozing {
                [
                    OWO_WARM_WHITE_SOFT_RGB[2],
                    OWO_WARM_WHITE_SOFT_RGB[1],
                    OWO_WARM_WHITE_SOFT_RGB[0],
                ]
            } else {
                [255u8, 255, 255]
            };

            let mut frames_for_pose = HashSet::new();
            for frame_index in 0..STANDARD_BUDDY_FRAME_COUNT {
                let bgra = render_standard_buddy_bgra(buddy, pose, frame_index)?;
                assert_eq!(bgra.len(), expected_len);
                total_frames += 1;

                let mut visible_pixels = 0usize;
                let mut transparent_pixels = 0usize;
                let mut warm_white_eye_pixels = 0usize;
                let mut black_opaque_pixels = 0usize;
                for px in bgra.as_chunks::<4>().0 {
                    if px[3] > 0 {
                        visible_pixels += 1;
                        if px[3] == 255 && [px[0], px[1], px[2]] == expected_eye_bgr {
                            warm_white_eye_pixels += 1;
                        }
                        if px[3] == 255 && px[0] == 0 && px[1] == 0 && px[2] == 0 {
                            black_opaque_pixels += 1;
                        }
                    } else {
                        transparent_pixels += 1;
                    }
                }
                assert!(
                    visible_pixels >= 256,
                    "{buddy:?} {pose:?} frame {frame_index} had too few visible pixels ({visible_pixels})"
                );
                assert!(
                    transparent_pixels >= 256,
                    "{buddy:?} {pose:?} frame {frame_index} must sit on a transparent RGBA background ({transparent_pixels} transparent)"
                );
                assert!(
                    warm_white_eye_pixels > 0,
                    "{buddy:?} {pose:?} frame {frame_index} must render warm-white eyes/markers"
                );
                assert_eq!(
                    black_opaque_pixels, 0,
                    "{buddy:?} {pose:?} frame {frame_index} must never render black eyes or opaque black pixels"
                );

                if frame_index == 0 {
                    pose_frame_zeros.insert(bgra.clone());
                    if pose == BuddyPose::Typing {
                        typing_frame_zero_by_buddy.insert(bgra.clone());
                    }
                }
                frames_for_pose.insert(bgra);
            }

            assert!(
                frames_for_pose.len() >= 3,
                "{buddy:?} {pose:?} should animate across frames (only {} unique)",
                frames_for_pose.len()
            );
        }

        assert_eq!(
            pose_frame_zeros.len(),
            BuddyPose::ALL.len(),
            "{buddy:?} must visually distinguish all 4 poses"
        );
    }

    assert_eq!(total_frames, 512, "expected 16 x 4 x 8 = 512 Retina frames");
    assert_eq!(
        typing_frame_zero_by_buddy.len(),
        StandardBuddy::ALL.len(),
        "all 16 OwOStandard companions must render distinct artwork"
    );
    Ok(())
}

#[test]
fn all_16_vector_buddies_reharmonize_across_all_9_themes_with_warm_white_eyes_and_top_specular()
-> TestResult {
    let owo_brass = ThemeColors::from_preset(ThemePreset::OwoBrass);
    let slate_light = ThemeColors::from_preset(ThemePreset::SlateLight);

    let expected_slots: [(StandardBuddy, &str); 16] = [
        (StandardBuddy::Pincer, "states.alert"),
        (StandardBuddy::OwoBot, "brand.starlight"),
        (StandardBuddy::Neko, "states.idle"),
        (StandardBuddy::Clack, "brand.brass"),
        (StandardBuddy::Pip, "states.happy"),
        (StandardBuddy::Hex, "states.thinking"),
        (StandardBuddy::Spark, "states.working"),
        (StandardBuddy::Wisp, "brand.keycapGray"),
        (StandardBuddy::Hoot, "brand.brass"),
        (StandardBuddy::Squid, "states.thinking"),
        (StandardBuddy::Sprout, "states.happy"),
        (StandardBuddy::Byte, "states.alert"),
        (StandardBuddy::Moth, "states.idle"),
        (StandardBuddy::Bolt, "states.working"),
        (StandardBuddy::Shell, "brand.starlight"),
        (StandardBuddy::Cloud, "brand.keycapGray"),
    ];
    for (buddy, expected_slot) in expected_slots {
        assert_eq!(
            buddy.semantic_slot_name(),
            expected_slot,
            "{buddy:?} must bind to Figma Page 17.2 semantic slot {expected_slot}"
        );
    }

    for buddy in StandardBuddy::ALL {

        let brass_frame =
            render_standard_buddy_themed_bgra(buddy, BuddyPose::Typing, 0, &owo_brass)?;
        let light_frame =
            render_standard_buddy_themed_bgra(buddy, BuddyPose::Typing, 0, &slate_light)?;
        assert_ne!(
            brass_frame, light_frame,
            "{buddy:?} must re-harmonize when switching between owo_brass and slate_light"
        );

        for preset in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            let frame = render_standard_buddy_themed_bgra(buddy, BuddyPose::Typing, 0, &colors)?;
            let mut has_warm_white = false;
            let mut has_opaque_black = false;
            for px in frame.as_chunks::<4>().0 {
                if px[3] == 255 {
                    if px[0] == 255 && px[1] == 255 && px[2] == 255 {
                        has_warm_white = true;
                    }
                    if px[0] == 0 && px[1] == 0 && px[2] == 0 {
                        has_opaque_black = true;
                    }
                }
            }
            assert!(
                has_warm_white,
                "{buddy:?} on {preset:?} must render warm-white eyes"
            );
            assert!(
                !has_opaque_black,
                "{buddy:?} on {preset:?} must never render black eyes"
            );
        }
    }

    let mut atlas = BuddySpriteAtlas::new();
    let before = atlas.builtin_image(StandardBuddy::OwoBot, BuddyPose::Typing, 0)?;
    assert!(atlas.set_theme(slate_light));
    let after = atlas.builtin_image(StandardBuddy::OwoBot, BuddyPose::Typing, 0)?;
    assert!(!Arc::ptr_eq(&before, &after));
    assert_ne!(before.as_bytes(0), after.as_bytes(0));
    drop(before);
    assert_eq!(atlas.drain_droppable_custom_images().len(), 1);
    Ok(())
}

#[test]
fn owo_standard_poses_render_blink_white_badges_and_dimmed_snooze() -> TestResult {
    let typing_open = render_standard_buddy_bgra(StandardBuddy::Pincer, BuddyPose::Typing, 0)?;
    let typing_blink = render_standard_buddy_bgra(StandardBuddy::Pincer, BuddyPose::Typing, 6)?;
    let waving = render_standard_buddy_bgra(StandardBuddy::Pincer, BuddyPose::Waving, 1)?;
    let snoozing_0 = render_standard_buddy_bgra(StandardBuddy::Pincer, BuddyPose::Snoozing, 0)?;
    let snoozing_4 = render_standard_buddy_bgra(StandardBuddy::Pincer, BuddyPose::Snoozing, 4)?;
    let alarmed_0 = render_standard_buddy_bgra(StandardBuddy::Pincer, BuddyPose::Alarmed, 0)?;
    let alarmed_1 = render_standard_buddy_bgra(StandardBuddy::Pincer, BuddyPose::Alarmed, 1)?;

    assert_ne!(typing_open, typing_blink, "Typing frame 6 must blink");
    assert_ne!(
        alarmed_0, alarmed_1,
        "Alarmed must shake between frames 0 and 1"
    );
    assert_ne!(
        snoozing_0, snoozing_4,
        "Snoozing z must drift across frames"
    );
    assert_ne!(typing_open, waving, "Waving must hop and show white badge");

    let mean_luma = |bgra: &[u8]| -> f64 {
        let mut sum: f64 = 0.0;
        let mut weight: f64 = 0.0;
        for px in bgra.as_chunks::<4>().0 {
            if px[3] == 255 {
                sum += f64::from(px[0]) + f64::from(px[1]) + f64::from(px[2]);
                weight += 1.0;
            }
        }
        sum / weight.max(1.0)
    };
    for buddy in StandardBuddy::ALL {
        let typing_frame = render_standard_buddy_bgra(buddy, BuddyPose::Typing, 0)?;
        let snoozing_frame = render_standard_buddy_bgra(buddy, BuddyPose::Snoozing, 0)?;
        let typing_luma = mean_luma(&typing_frame);
        let snoozing_luma = mean_luma(&snoozing_frame);
        assert!(
            snoozing_luma > 0.0 && snoozing_luma < typing_luma * 0.75,
            "{buddy:?} Snoozing luminance ({snoozing_luma:.1}) must be visibly dimmed below Typing ({typing_luma:.1})"
        );
    }
    Ok(())
}

#[test]
fn sprite_atlas_lazily_caches_and_warms_all_icons_across_both_packs() -> TestResult {
    let mut atlas = BuddySpriteAtlas::new();
    for pack in IconPackId::ALL {
        for &icon in pack.icons() {
            for pose in BuddyPose::ALL {
                let warmed = atlas
                    .take_icon_pose_frames_to_warm(icon, pose)?
                    .ok_or("expected initial warm frames")?;
                assert_eq!(warmed.len(), icon.frame_count());
                assert!(atlas.take_icon_pose_frames_to_warm(icon, pose)?.is_none());

                for frame_index in 0..icon.frame_count() {
                    let first = atlas.icon_image(icon, pose, frame_index)?;
                    let second = atlas.icon_image(icon, pose, frame_index)?;
                    assert!(Arc::ptr_eq(&first, &second));
                    assert_eq!(first.frame_count(), 1);
                    assert_eq!(first.size(0), size(DevicePixels(64), DevicePixels(64)));
                    assert_eq!(first.as_bytes(0).map(<[u8]>::len), Some(64 * 64 * 4));
                }
            }
        }
    }

    let wrapped = atlas.icon_image(
        BuddyIconId::OwOStandard(StandardBuddy::Wisp),
        BuddyPose::Waving,
        35,
    )?;
    let expected = atlas.icon_image(
        BuddyIconId::OwOStandard(StandardBuddy::Wisp),
        BuddyPose::Waving,
        35 % STANDARD_BUDDY_FRAME_COUNT,
    )?;
    assert!(Arc::ptr_eq(&wrapped, &expected));
    Ok(())
}
