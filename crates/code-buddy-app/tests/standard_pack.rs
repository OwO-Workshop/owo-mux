use std::collections::HashSet;
use std::sync::Arc;

use code_buddy_app::buddy_sprites::BuddySpriteAtlas;
use code_buddy_app::standard_pack::{STANDARD_SPRITE_PIXEL_DIM, render_standard_buddy_bgra};
use code_buddy_core::{
    BuddyIconId, BuddyPose, IconPackId, STANDARD_BUDDY_FRAME_COUNT, StandardBuddy,
};
use gpui::{DevicePixels, size};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn standard_pack_renders_anti_aliased_64x64_bgra_frames_for_all_companions_poses_and_frames()
-> TestResult {
    assert_eq!(STANDARD_SPRITE_PIXEL_DIM, 64);
    let expected_len =
        (STANDARD_SPRITE_PIXEL_DIM as usize) * (STANDARD_SPRITE_PIXEL_DIM as usize) * 4;
    let mut typing_frame_zero_by_buddy = HashSet::new();

    for buddy in StandardBuddy::ALL {
        let mut pose_frame_zeros = HashSet::new();
        for pose in BuddyPose::ALL {
            let mut frames_for_pose = HashSet::new();
            for frame_index in 0..STANDARD_BUDDY_FRAME_COUNT {
                let bgra = render_standard_buddy_bgra(buddy, pose, frame_index);
                assert_eq!(bgra.len(), expected_len);

                let mut visible_pixels = 0usize;
                let mut anti_aliased_pixels = 0usize;
                for px in bgra.as_chunks::<4>().0 {
                    if px[3] > 0 {
                        visible_pixels += 1;
                    }
                    if px[3] > 0 && px[3] < 255 {
                        anti_aliased_pixels += 1;
                    }
                }
                assert!(
                    visible_pixels >= 400,
                    "{buddy:?} {pose:?} frame {frame_index} had too few visible pixels ({visible_pixels})"
                );
                assert!(
                    anti_aliased_pixels >= 16,
                    "{buddy:?} {pose:?} frame {frame_index} must have smooth anti-aliased SDF edges (got {anti_aliased_pixels})"
                );
                assert_eq!(
                    bgra[3], 0,
                    "{buddy:?} {pose:?} frame {frame_index} top-left corner should stay transparent"
                );
                let dim = STANDARD_SPRITE_PIXEL_DIM as usize;
                for x in 0..dim {
                    assert_eq!(
                        bgra[x * 4 + 3],
                        0,
                        "{buddy:?} {pose:?} frame {frame_index} clipped top border at x={x}"
                    );
                    assert_eq!(
                        bgra[((dim - 1) * dim + x) * 4 + 3],
                        0,
                        "{buddy:?} {pose:?} frame {frame_index} clipped bottom border at x={x}"
                    );
                }
                for y in 0..dim {
                    assert_eq!(
                        bgra[(y * dim) * 4 + 3],
                        0,
                        "{buddy:?} {pose:?} frame {frame_index} clipped left border at y={y}"
                    );
                    assert_eq!(
                        bgra[(y * dim + (dim - 1)) * 4 + 3],
                        0,
                        "{buddy:?} {pose:?} frame {frame_index} clipped right border at y={y}"
                    );
                }

                if frame_index == 0 {
                    pose_frame_zeros.insert(bgra.clone());
                    if pose == BuddyPose::Typing {
                        typing_frame_zero_by_buddy.insert(bgra.clone());
                    }
                }
                frames_for_pose.insert(bgra);
            }

            assert!(
                frames_for_pose.len() >= 4,
                "{buddy:?} {pose:?} should animate smoothly across frames (only {} unique)",
                frames_for_pose.len()
            );
        }

        assert_eq!(
            pose_frame_zeros.len(),
            BuddyPose::ALL.len(),
            "{buddy:?} must visually distinguish all 4 poses"
        );
    }

    assert_eq!(
        typing_frame_zero_by_buddy.len(),
        StandardBuddy::ALL.len(),
        "all 8 StandardBuddy companions must render distinct geometry/palettes"
    );
    Ok(())
}

#[test]
fn standard_pack_poses_render_typing_blink_amber_exclamation_dimmed_snooze_z_and_red_question() {
    let dim = STANDARD_SPRITE_PIXEL_DIM as usize;
    let typing_open = render_standard_buddy_bgra(StandardBuddy::Squircle, BuddyPose::Typing, 0);
    let typing_blink = render_standard_buddy_bgra(StandardBuddy::Squircle, BuddyPose::Typing, 6);
    let waving = render_standard_buddy_bgra(StandardBuddy::Squircle, BuddyPose::Waving, 1);
    let snoozing_0 = render_standard_buddy_bgra(StandardBuddy::Squircle, BuddyPose::Snoozing, 0);
    let snoozing_4 = render_standard_buddy_bgra(StandardBuddy::Squircle, BuddyPose::Snoozing, 4);
    let alarmed_0 = render_standard_buddy_bgra(StandardBuddy::Squircle, BuddyPose::Alarmed, 0);
    let alarmed_1 = render_standard_buddy_bgra(StandardBuddy::Squircle, BuddyPose::Alarmed, 1);

    assert_ne!(typing_open, typing_blink, "Typing frame 6 must blink");
    assert_ne!(
        alarmed_0, alarmed_1,
        "Alarmed must shake between frames 0 and 1"
    );
    assert_ne!(
        snoozing_0, snoozing_4,
        "Snoozing z must drift across frames"
    );

    let count_top_right = |bgra: &[u8], predicate: fn([u8; 4]) -> bool| -> usize {
        let mut count = 0usize;
        for y in 0..28 {
            for x in 38..dim {
                let off = (y * dim + x) * 4;
                let px = [bgra[off], bgra[off + 1], bgra[off + 2], bgra[off + 3]];
                if predicate(px) {
                    count += 1;
                }
            }
        }
        count
    };

    let is_amber_bgra = |px: [u8; 4]| px[3] >= 180 && px[2] >= 200 && px[1] >= 140 && px[0] <= 100;
    let is_red_bgra = |px: [u8; 4]| px[3] >= 180 && px[2] >= 190 && px[1] <= 110 && px[0] <= 110;
    let is_snooze_z_bgra =
        |px: [u8; 4]| px[3] >= 140 && px[0] >= 130 && px[1] >= 130 && px[2] >= 130;

    assert_eq!(count_top_right(&typing_open, is_amber_bgra), 0);
    assert!(
        count_top_right(&waving, is_amber_bgra) >= 20,
        "Waving must render amber `!` badge in top-right quadrant"
    );

    assert_eq!(count_top_right(&typing_open, is_red_bgra), 0);
    assert!(
        count_top_right(&alarmed_0, is_red_bgra) >= 20,
        "Alarmed must render red `?` badge in top-right quadrant"
    );

    assert!(
        count_top_right(&snoozing_0, is_snooze_z_bgra) >= 12,
        "Snoozing must render drifting `z` glyph in top-right quadrant"
    );

    let mean_luma = |bgra: &[u8]| -> f64 {
        let mut sum: f64 = 0.0;
        let mut weight: f64 = 0.0;
        for px in bgra.as_chunks::<4>().0 {
            if px[3] > 200 {
                sum += f64::from(px[0]) + f64::from(px[1]) + f64::from(px[2]);
                weight += 1.0;
            }
        }
        sum / weight.max(1.0)
    };
    let typing_luma = mean_luma(&typing_open);
    let snoozing_luma = mean_luma(&snoozing_0);
    assert!(
        snoozing_luma > 0.0 && snoozing_luma < typing_luma * 0.85,
        "Snoozing luminance ({snoozing_luma:.1}) must be visibly dimmed below Typing ({typing_luma:.1})"
    );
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
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost),
        BuddyPose::Waving,
        35,
    )?;
    let expected = atlas.icon_image(
        BuddyIconId::CodeBuddyStandard(StandardBuddy::Ghost),
        BuddyPose::Waving,
        35 % STANDARD_BUDDY_FRAME_COUNT,
    )?;
    assert!(Arc::ptr_eq(&wrapped, &expected));
    Ok(())
}
