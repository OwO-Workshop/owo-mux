use std::collections::HashSet;
use std::sync::Arc;

use gpui::{DevicePixels, size};
use owo_mux_app::buddy_sprites::BuddySpriteAtlas;
use owo_mux_app::standard_pack::{
    OWO_SHEET_HEIGHT, OWO_SHEET_WIDTH, OWO_SNOOZING_LUMA_SCALE, STANDARD_SPRITE_PIXEL_DIM,
    render_standard_buddy_bgra,
};
use owo_mux_core::{BuddyIconId, BuddyPose, IconPackId, STANDARD_BUDDY_FRAME_COUNT, StandardBuddy};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Uniformly dims an RGB triplet by `OWO_SNOOZING_LUMA_SCALE` and returns BGRA channel order.
fn expected_snoozing_bgr(rgb: [u8; 3]) -> [u8; 3] {
    let r = (f32::from(rgb[0]) * OWO_SNOOZING_LUMA_SCALE)
        .round()
        .clamp(0.0, 255.0) as u8;
    let g = (f32::from(rgb[1]) * OWO_SNOOZING_LUMA_SCALE)
        .round()
        .clamp(0.0, 255.0) as u8;
    let b = (f32::from(rgb[2]) * OWO_SNOOZING_LUMA_SCALE)
        .round()
        .clamp(0.0, 255.0) as u8;
    [b, g, r]
}

#[test]
fn owo_standard_pack_renders_two_color_64x64_bgra_frames_for_all_16_characters_poses_and_frames()
-> TestResult {
    assert_eq!(StandardBuddy::ALL.len(), 16);
    assert_eq!(STANDARD_SPRITE_PIXEL_DIM, 64);
    assert_eq!(OWO_SHEET_WIDTH, 512);
    assert_eq!(OWO_SHEET_HEIGHT, 4096);
    let expected_len =
        (STANDARD_SPRITE_PIXEL_DIM as usize) * (STANDARD_SPRITE_PIXEL_DIM as usize) * 4;
    let mut typing_frame_zero_by_buddy = HashSet::new();
    let mut total_frames = 0usize;

    for buddy in StandardBuddy::ALL {
        let mut pose_frame_zeros = HashSet::new();
        let sig_rgb = buddy.signature_rgb();
        let full_bgr = [sig_rgb[2], sig_rgb[1], sig_rgb[0]];
        let white_bgr = [255u8, 255, 255];
        let dim_bgr = expected_snoozing_bgr(sig_rgb);
        let dim_white_bgr = expected_snoozing_bgr([255, 255, 255]);

        for pose in BuddyPose::ALL {
            let expected_bgr: HashSet<[u8; 3]> = if pose == BuddyPose::Snoozing {
                HashSet::from([dim_bgr, dim_white_bgr])
            } else {
                HashSet::from([full_bgr, white_bgr])
            };

            let mut frames_for_pose = HashSet::new();
            for frame_index in 0..STANDARD_BUDDY_FRAME_COUNT {
                let bgra = render_standard_buddy_bgra(buddy, pose, frame_index)?;
                assert_eq!(bgra.len(), expected_len);
                total_frames += 1;

                let mut visible_pixels = 0usize;
                let mut transparent_pixels = 0usize;
                let mut observed_bgr = HashSet::new();
                for px in bgra.as_chunks::<4>().0 {
                    assert!(
                        px[3] == 0 || px[3] == 255,
                        "{buddy:?} {pose:?} frame {frame_index} must have crisp opaque or transparent pixels"
                    );
                    if px[3] == 255 {
                        visible_pixels += 1;
                        observed_bgr.insert([px[0], px[1], px[2]]);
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
                assert_eq!(
                    observed_bgr, expected_bgr,
                    "{buddy:?} {pose:?} frame {frame_index} violated strict 2-color BGRA palette"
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
