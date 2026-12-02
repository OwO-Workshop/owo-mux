use std::collections::HashSet;
use std::sync::Arc;

use code_buddy_app::agent_sprites::{AGENT_SPRITE_PIXEL_DIM, render_agent_buddy_bgra};
use code_buddy_app::buddy_sprites::BuddySpriteAtlas;
use code_buddy_core::{
    AGENT_BUDDY_FRAME_COUNT, BuddyIconId, BuddyPose, DetectedAgentKind, IconPackId,
};
use gpui::{DevicePixels, size};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn agent_pack_renders_valid_distinct_unclipped_64x64_bgra_frames_for_all_agents_poses_and_frames()
-> TestResult {
    assert_eq!(AGENT_SPRITE_PIXEL_DIM, 64);
    assert_eq!(AGENT_BUDDY_FRAME_COUNT, 8);
    let dim = AGENT_SPRITE_PIXEL_DIM as usize;
    let expected_len = dim * dim * 4;
    let mut typing_frame_zero_by_agent = HashSet::new();

    for agent in DetectedAgentKind::ALL {
        let mut pose_frame_zeros = HashSet::new();
        for pose in BuddyPose::ALL {
            let mut frames_for_pose = HashSet::new();
            for frame_index in 0..AGENT_BUDDY_FRAME_COUNT {
                let bgra = render_agent_buddy_bgra(agent, pose, frame_index);
                assert_eq!(bgra.len(), expected_len);

                let mut visible_pixels = 0usize;
                for px in bgra.as_chunks::<4>().0 {
                    if px[3] > 0 {
                        visible_pixels += 1;
                    }
                }
                assert!(
                    visible_pixels >= 350,
                    "{agent:?} {pose:?} frame {frame_index} had too few visible pixels ({visible_pixels})"
                );

                for x in 0..dim {
                    assert_eq!(
                        bgra[x * 4 + 3],
                        0,
                        "{agent:?} {pose:?} frame {frame_index} clipped top border at x={x}"
                    );
                    assert_eq!(
                        bgra[((dim - 1) * dim + x) * 4 + 3],
                        0,
                        "{agent:?} {pose:?} frame {frame_index} clipped bottom border at x={x}"
                    );
                }
                for y in 0..dim {
                    assert_eq!(
                        bgra[(y * dim) * 4 + 3],
                        0,
                        "{agent:?} {pose:?} frame {frame_index} clipped left border at y={y}"
                    );
                    assert_eq!(
                        bgra[(y * dim + (dim - 1)) * 4 + 3],
                        0,
                        "{agent:?} {pose:?} frame {frame_index} clipped right border at y={y}"
                    );
                }

                if frame_index == 0 {
                    pose_frame_zeros.insert(bgra.clone());
                    if pose == BuddyPose::Typing {
                        typing_frame_zero_by_agent.insert(bgra.clone());
                    }
                }
                frames_for_pose.insert(bgra);
            }

            let min_distinct = if agent == DetectedAgentKind::Shell && pose == BuddyPose::Typing {
                2
            } else {
                4
            };
            assert!(
                frames_for_pose.len() >= min_distinct,
                "{agent:?} {pose:?} should animate across frames (only {} unique, expected >= {min_distinct})",
                frames_for_pose.len()
            );
        }

        assert_eq!(
            pose_frame_zeros.len(),
            BuddyPose::ALL.len(),
            "{agent:?} must visually distinguish all 4 poses"
        );
    }

    assert_eq!(
        typing_frame_zero_by_agent.len(),
        DetectedAgentKind::ALL.len(),
        "all 4 DetectedAgentKind icons must render distinct artwork"
    );
    Ok(())
}

#[test]
fn agent_pack_poses_render_waving_exclamation_snooze_dimming_and_alarmed_question() {
    let dim = AGENT_SPRITE_PIXEL_DIM as usize;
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

    for agent in DetectedAgentKind::ALL {
        let typing = render_agent_buddy_bgra(agent, BuddyPose::Typing, 0);
        let waving = render_agent_buddy_bgra(agent, BuddyPose::Waving, 1);
        let snoozing = render_agent_buddy_bgra(agent, BuddyPose::Snoozing, 0);
        let alarmed = render_agent_buddy_bgra(agent, BuddyPose::Alarmed, 0);

        assert!(
            count_top_right(&waving, is_amber_bgra) >= 16,
            "{agent:?} Waving must render amber `!` badge"
        );
        assert!(
            count_top_right(&alarmed, is_red_bgra) >= 16,
            "{agent:?} Alarmed must render red `?` badge"
        );
        assert!(
            count_top_right(&snoozing, is_snooze_z_bgra) >= 10,
            "{agent:?} Snoozing must render drifting `z` glyph"
        );

        let typing_luma = mean_luma(&typing);
        let snoozing_luma = mean_luma(&snoozing);
        assert!(
            snoozing_luma > 0.0 && snoozing_luma < typing_luma * 0.88,
            "{agent:?} Snoozing luminance ({snoozing_luma:.1}) must be dimmed below Typing ({typing_luma:.1})"
        );
    }
}

#[test]
fn sprite_atlas_lazily_caches_and_warms_all_pack3_agent_icons() -> TestResult {
    let mut atlas = BuddySpriteAtlas::new();
    for &icon in IconPackId::Agent.icons() {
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

    let wrapped = atlas.icon_image(
        BuddyIconId::Agent(DetectedAgentKind::ClaudeCode),
        BuddyPose::Typing,
        19,
    )?;
    let expected = atlas.icon_image(
        BuddyIconId::Agent(DetectedAgentKind::ClaudeCode),
        BuddyPose::Typing,
        19 % AGENT_BUDDY_FRAME_COUNT,
    )?;
    assert!(Arc::ptr_eq(&wrapped, &expected));
    Ok(())
}
