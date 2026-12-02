use std::f32::consts::{FRAC_PI_6, TAU};

use code_buddy_core::{AGENT_BUDDY_FRAME_COUNT, BuddyPose, DetectedAgentKind};

use crate::standard_pack::{
    aa_coverage, composite_over, composite_pose_badge, lerp, sd_circle, sd_four_point_star,
    sd_regular_hexagon, sd_segment, to_u8_channel,
};

/// Target Retina physical pixel edge length (64x64 BGRA8, 1:1 at 2x scale for 32x32 logical display).
pub const AGENT_SPRITE_PIXEL_DIM: u32 = 64;
/// Logical pixel-art grid edge length upscaled 2x nearest-neighbor for pixel sprites (`ClaudeCode`, `Shell`).
const PIXEL_GRID_DIM: usize = 32;
/// Integer upscale factor turning 32x32 pixel grids into crisp 64x64 Retina BGRA8 buffers.
const PIXEL_UPSCALE: usize = 2;
/// Number of BGRA channels per pixel.
const BGRA_BYTES_PER_PIXEL: usize = 4;
/// Canvas center coordinate in 64x64 pixel space.
const CANVAS_CENTER_PX: f32 = 32.0;
/// Number of animation frames per cycle as `f32`.
const FRAME_COUNT_F32: f32 = AGENT_BUDDY_FRAME_COUNT as f32;
/// Maximum 8-bit channel value as `f32`.
const CHANNEL_MAX_F32: f32 = 255.0;
/// Snoozing luminance dimming multiplier matching Pack 1 and Pack 2 (~62%).
const SNOOZING_LUMA_SCALE: f32 = 0.62;
/// Minimum X pixel coordinate for top-right pose badge compositing.
const BADGE_MIN_X_PX: f32 = 38.0;
/// Maximum Y pixel coordinate for top-right pose badge compositing.
const BADGE_MAX_Y_PX: f32 = 30.0;
/// Crisp dark outline stroke thickness in pixels for analytical SDF agent icons.
const SDF_OUTLINE_WIDTH_PX: f32 = 1.5;
/// Frame index in `BuddyPose::Typing` where `ClaudeCode` blinks its pixel eyes.
const CLAUDE_BLINK_FRAME: usize = 6;

/// Dark readability ink outline RGB (`#151828`) shared by analytical SDF agent icons.
const INK_COLOR: [f32; 3] = [21.0, 24.0, 40.0];
/// Bright crisp white RGB (`#F8FAFC`) for glints and orbiting sparkles.
const WHITE_COLOR: [f32; 3] = [248.0, 250.0, 252.0];

/// Terracotta/coral pixel critter palette (`ClaudeCode`).
const CLAUDE_OUTLINE: [u8; 4] = [38, 22, 18, 255];
const CLAUDE_BODY: [u8; 4] = [217, 119, 87, 255];
const CLAUDE_HIGHLIGHT: [u8; 4] = [240, 158, 126, 255];
const CLAUDE_SHADOW: [u8; 4] = [176, 82, 54, 255];
const CLAUDE_EYE: [u8; 4] = [28, 18, 16, 255];
const CLAUDE_SCLERA: [u8; 4] = [248, 250, 252, 255];

/// Retro pixel Terminal Buddy (`>_`) palette (`Shell`).
const SHELL_OUTLINE: [u8; 4] = [12, 18, 30, 255];
const SHELL_BEZEL: [u8; 4] = [56, 68, 88, 255];
const SHELL_BEZEL_TOP: [u8; 4] = [92, 108, 134, 255];
const SHELL_SCREEN: [u8; 4] = [18, 26, 42, 255];
const SHELL_PROMPT: [u8; 4] = [52, 211, 153, 255];
const SHELL_PROMPT_BRIGHT: [u8; 4] = [134, 239, 172, 255];
const SHELL_CURSOR_DIM: [u8; 4] = [30, 92, 74, 255];
const SHELL_ALERT_PROMPT: [u8; 4] = [251, 113, 133, 255];
const SHELL_FEET: [u8; 4] = [74, 88, 112, 255];

/// Cyan -> blue -> violet palette stops for `GeminiAntigravity`.
const GEMINI_CYAN: [f32; 3] = [34.0, 211.0, 238.0];
const GEMINI_BLUE: [f32; 3] = [59.0, 130.0, 246.0];
const GEMINI_VIOLET: [f32; 3] = [139.0, 92.0, 246.0];
const GEMINI_SPARKLE: [f32; 3] = [224.0, 242.0, 254.0];

/// Emerald / teal / ice palette stops for `Codex`.
const CODEX_ICE: [f32; 3] = [207.0, 250.0, 254.0];
const CODEX_EMERALD: [f32; 3] = [16.0, 185.0, 129.0];
const CODEX_TEAL: [f32; 3] = [13.0, 148.0, 136.0];
const CODEX_DEEP: [f32; 3] = [6.0, 95.0, 70.0];

/// Per-frame logical pixel hop offsets for pixel-grid sprites in `BuddyPose::Waving`.
const PIXEL_WAVING_DY: [i32; AGENT_BUDDY_FRAME_COUNT] = [0, -2, -3, -2, 0, -2, -3, -1];
/// Per-frame logical pixel horizontal jitter for pixel-grid sprites in `BuddyPose::Alarmed`.
const PIXEL_ALARMED_DX: [i32; AGENT_BUDDY_FRAME_COUNT] = [-2, 2, -1, 2, -2, 1, -1, 1];
/// Per-frame logical pixel vertical jitter for pixel-grid sprites in `BuddyPose::Alarmed`.
const PIXEL_ALARMED_DY: [i32; AGENT_BUDDY_FRAME_COUNT] = [0, -1, 1, -1, 0, -1, 1, 0];

/// Per-frame 64px vertical hop offsets for SDF agent sprites in `BuddyPose::Waving`.
const SDF_WAVING_DY: [f32; AGENT_BUDDY_FRAME_COUNT] =
    [0.5, -4.0, -5.0, -2.5, 0.5, -3.5, -4.5, -2.0];
/// Per-frame 64px horizontal jitter for SDF agent sprites in `BuddyPose::Alarmed`.
const SDF_ALARMED_DX: [f32; AGENT_BUDDY_FRAME_COUNT] = [-2.8, 2.8, -2.4, 2.4, -2.6, 2.6, -2.0, 2.0];
/// Per-frame 64px vertical jitter for SDF agent sprites in `BuddyPose::Alarmed`.
const SDF_ALARMED_DY: [f32; AGENT_BUDDY_FRAME_COUNT] = [0.0, -1.2, 0.5, -1.0, 0.0, -1.2, 0.4, -0.8];

/// Precomputed pose badge drift and luminance parameters shared by all Pack 3 sprites.
#[derive(Clone, Copy)]
struct PoseBadgeParams {
    badge_dx: f32,
    badge_dy: f32,
    z_alpha: f32,
    luma_scale: f32,
}

/// Renders one animated Pack 3 `"Agent (Auto)"` icon frame into a 64x64 Retina BGRA8 buffer (`16,384` bytes).
pub fn render_agent_buddy_bgra(
    agent: DetectedAgentKind,
    pose: BuddyPose,
    frame_index: usize,
) -> Vec<u8> {
    let frame = frame_index % AGENT_BUDDY_FRAME_COUNT;
    match agent {
        DetectedAgentKind::ClaudeCode => render_claude_pixel_bgra(pose, frame),
        DetectedAgentKind::GeminiAntigravity => render_gemini_star_bgra(pose, frame),
        DetectedAgentKind::Codex => render_codex_knot_bgra(pose, frame),
        DetectedAgentKind::Shell => render_shell_buddy_bgra(pose, frame),
    }
}

/// Computes shared pose badge offsets and snooze dimming for `pose` and `frame`.
fn pose_badge_params(pose: BuddyPose, frame: usize) -> PoseBadgeParams {
    match pose {
        BuddyPose::Typing => PoseBadgeParams {
            badge_dx: 0.0,
            badge_dy: 0.0,
            z_alpha: 0.0,
            luma_scale: 1.0,
        },
        BuddyPose::Waving => PoseBadgeParams {
            badge_dx: 0.0,
            badge_dy: if frame.is_multiple_of(2) { 0.0 } else { -1.4 },
            z_alpha: 0.0,
            luma_scale: 1.0,
        },
        BuddyPose::Snoozing => {
            let drift = frame as f32 / FRAME_COUNT_F32;
            PoseBadgeParams {
                badge_dx: drift * 4.0,
                badge_dy: -drift * 4.5,
                z_alpha: (1.0 - (drift - 0.35).abs() * 0.9).clamp(0.55, 1.0),
                luma_scale: SNOOZING_LUMA_SCALE,
            }
        }
        BuddyPose::Alarmed => PoseBadgeParams {
            badge_dx: 0.0,
            badge_dy: if frame.is_multiple_of(2) { -1.0 } else { 0.8 },
            z_alpha: 0.0,
            luma_scale: 1.0,
        },
    }
}

/// Logical 32x32 RGBA pixel canvas used to author crisp pixel-art Pack 3 sprites before 2x Retina upscaling.
struct PixelGrid32 {
    rgba: [[u8; 4]; PIXEL_GRID_DIM * PIXEL_GRID_DIM],
}

impl PixelGrid32 {
    /// Creates an empty transparent 32x32 pixel grid.
    fn new() -> Self {
        Self {
            rgba: [[0, 0, 0, 0]; PIXEL_GRID_DIM * PIXEL_GRID_DIM],
        }
    }

    /// Sets pixel `(x, y)` inside the safe interior (`1..31`) so 2x upscaled sprites never clip 64x64 borders.
    fn set(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if !(1..=(PIXEL_GRID_DIM as i32 - 2)).contains(&x)
            || !(1..=(PIXEL_GRID_DIM as i32 - 2)).contains(&y)
        {
            return;
        }
        self.rgba[y as usize * PIXEL_GRID_DIM + x as usize] = color;
    }

    /// Fills an axis-aligned rectangle `[x0..x1, y0..y1)` with `color`.
    fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 4]) {
        for y in y0..y1 {
            for x in x0..x1 {
                self.set(x, y, color);
            }
        }
    }

    /// Adds a 1-pixel 4-connected outline around every non-transparent pixel using `outline_color`.
    fn apply_outline(&mut self, outline_color: [u8; 4]) {
        let original = self.rgba;
        for y in 1..(PIXEL_GRID_DIM - 1) {
            for x in 1..(PIXEL_GRID_DIM - 1) {
                let idx = y * PIXEL_GRID_DIM + x;
                if original[idx][3] > 0 {
                    continue;
                }
                let has_neighbor = original[idx - 1][3] > 0
                    || original[idx + 1][3] > 0
                    || original[idx - PIXEL_GRID_DIM][3] > 0
                    || original[idx + PIXEL_GRID_DIM][3] > 0;
                if has_neighbor {
                    self.rgba[idx] = outline_color;
                }
            }
        }
    }

    /// Upscales the 32x32 grid 2x nearest-neighbor into 64x64 BGRA8, applying snooze dimming and top-right pose badges.
    fn finish_bgra64(&self, pose: BuddyPose, frame: usize) -> Vec<u8> {
        let dim = AGENT_SPRITE_PIXEL_DIM as usize;
        let mut bgra = vec![0u8; dim * dim * BGRA_BYTES_PER_PIXEL];
        let badge = pose_badge_params(pose, frame);
        let has_badge = pose != BuddyPose::Typing;

        for py in 0..dim {
            let sy = py / PIXEL_UPSCALE;
            let fy = py as f32 + 0.5;
            let row_base = py * dim * BGRA_BYTES_PER_PIXEL;
            let in_badge_y = has_badge && fy <= BADGE_MAX_Y_PX;

            for px in 0..dim {
                let sx = px / PIXEL_UPSCALE;
                let fx = px as f32 + 0.5;
                let src = self.rgba[sy * PIXEL_GRID_DIM + sx];
                let in_badge_box = in_badge_y && fx >= BADGE_MIN_X_PX;

                if src[3] == 0 && !in_badge_box {
                    continue;
                }

                let mut out_r = f32::from(src[0]) * badge.luma_scale;
                let mut out_g = f32::from(src[1]) * badge.luma_scale;
                let mut out_b = f32::from(src[2]) * badge.luma_scale;
                let mut out_a = f32::from(src[3]) / CHANNEL_MAX_F32;

                if in_badge_box {
                    composite_pose_badge(
                        pose,
                        fx,
                        fy,
                        badge.badge_dx,
                        badge.badge_dy,
                        badge.z_alpha,
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                    );
                }

                if out_a > 0.0 {
                    let off = row_base + px * BGRA_BYTES_PER_PIXEL;
                    bgra[off] = to_u8_channel(out_b);
                    bgra[off + 1] = to_u8_channel(out_g);
                    bgra[off + 2] = to_u8_channel(out_r);
                    bgra[off + 3] = to_u8_channel(out_a * CHANNEL_MAX_F32);
                }
            }
        }
        bgra
    }
}

/// Renders the original terracotta/coral pixel critter (`ClaudeCode`) with bouncy walk, hop+`!`, snooze, and alarmed jitter+`?`.
fn render_claude_pixel_bgra(pose: BuddyPose, frame: usize) -> Vec<u8> {
    let mut grid = PixelGrid32::new();

    let (dx, dy) = match pose {
        BuddyPose::Typing => {
            let walk_bob = if matches!(frame, 1 | 2 | 5 | 6) {
                -1
            } else {
                0
            };
            (0, walk_bob)
        }
        BuddyPose::Waving => (0, PIXEL_WAVING_DY[frame]),
        BuddyPose::Snoozing => (0, if frame < 4 { 1 } else { 2 }),
        BuddyPose::Alarmed => (PIXEL_ALARMED_DX[frame], PIXEL_ALARMED_DY[frame]),
    };

    let body_top = 10 + dy;
    let body_bot = 20 + dy;
    let body_left = 8 + dx;
    let body_right = 24 + dx;

    grid.fill_rect(body_left, body_top, body_right, body_bot, CLAUDE_BODY);
    grid.fill_rect(
        body_left + 1,
        body_top,
        body_right - 1,
        body_top + 2,
        CLAUDE_HIGHLIGHT,
    );
    grid.fill_rect(body_left, body_bot - 2, body_right, body_bot, CLAUDE_SHADOW);

    let (left_arm_y, right_arm_y) = match pose {
        BuddyPose::Typing => {
            let phase = frame % 4;
            match phase {
                0 => (body_top + 3, body_top + 4),
                1 => (body_top + 2, body_top + 4),
                2 => (body_top + 4, body_top + 3),
                _ => (body_top + 4, body_top + 2),
            }
        }
        BuddyPose::Waving => (body_top + 1, body_top + 1),
        BuddyPose::Snoozing => (body_top + 5, body_top + 5),
        BuddyPose::Alarmed => (body_top + 1, body_top + 2),
    };
    grid.fill_rect(
        body_left - 2,
        left_arm_y,
        body_left,
        left_arm_y + 3,
        CLAUDE_BODY,
    );
    grid.fill_rect(
        body_right,
        right_arm_y,
        body_right + 2,
        right_arm_y + 3,
        CLAUDE_BODY,
    );

    let leg_xs = [body_left + 1, body_left + 5, body_left + 9, body_left + 13];
    for (leg_idx, &lx) in leg_xs.iter().enumerate() {
        let lift = match pose {
            BuddyPose::Typing => {
                if (frame + leg_idx).is_multiple_of(4) {
                    1
                } else {
                    0
                }
            }
            BuddyPose::Waving => i32::from(frame % 2 == 1),
            BuddyPose::Snoozing => 1,
            BuddyPose::Alarmed => i32::from((frame + leg_idx).is_multiple_of(2)),
        };
        let leg_h = 4 - lift;
        grid.fill_rect(lx, body_bot, lx + 2, body_bot + leg_h, CLAUDE_SHADOW);
        grid.fill_rect(lx, body_bot, lx + 2, body_bot + 1, CLAUDE_BODY);
    }

    grid.apply_outline(CLAUDE_OUTLINE);

    let eye_y = body_top + 4;
    let left_eye_x = body_left + 4;
    let right_eye_x = body_right - 6;
    match pose {
        BuddyPose::Typing => {
            if frame == CLAUDE_BLINK_FRAME {
                grid.fill_rect(left_eye_x, eye_y + 1, left_eye_x + 2, eye_y + 2, CLAUDE_EYE);
                grid.fill_rect(
                    right_eye_x,
                    eye_y + 1,
                    right_eye_x + 2,
                    eye_y + 2,
                    CLAUDE_EYE,
                );
            } else {
                grid.fill_rect(left_eye_x, eye_y, left_eye_x + 2, eye_y + 3, CLAUDE_EYE);
                grid.fill_rect(right_eye_x, eye_y, right_eye_x + 2, eye_y + 3, CLAUDE_EYE);
                grid.set(left_eye_x, eye_y, CLAUDE_SCLERA);
                grid.set(right_eye_x, eye_y, CLAUDE_SCLERA);
            }
        }
        BuddyPose::Waving => {
            grid.set(left_eye_x, eye_y + 1, CLAUDE_EYE);
            grid.set(left_eye_x + 1, eye_y, CLAUDE_EYE);
            grid.set(left_eye_x + 2, eye_y + 1, CLAUDE_EYE);
            grid.set(right_eye_x - 1, eye_y + 1, CLAUDE_EYE);
            grid.set(right_eye_x, eye_y, CLAUDE_EYE);
            grid.set(right_eye_x + 1, eye_y + 1, CLAUDE_EYE);
        }
        BuddyPose::Snoozing => {
            grid.fill_rect(left_eye_x, eye_y + 1, left_eye_x + 3, eye_y + 2, CLAUDE_EYE);
            grid.fill_rect(
                right_eye_x - 1,
                eye_y + 1,
                right_eye_x + 2,
                eye_y + 2,
                CLAUDE_EYE,
            );
        }
        BuddyPose::Alarmed => {
            grid.fill_rect(
                left_eye_x - 1,
                eye_y - 1,
                left_eye_x + 2,
                eye_y + 2,
                CLAUDE_SCLERA,
            );
            grid.fill_rect(
                right_eye_x,
                eye_y - 1,
                right_eye_x + 3,
                eye_y + 2,
                CLAUDE_SCLERA,
            );
            grid.set(left_eye_x, eye_y, CLAUDE_EYE);
            grid.set(right_eye_x + 1, eye_y, CLAUDE_EYE);
        }
    }

    grid.finish_bgra64(pose, frame)
}

/// Renders the retro pixel Terminal Buddy (`>_`) with blinking cursor and pose animations (`Shell`).
fn render_shell_buddy_bgra(pose: BuddyPose, frame: usize) -> Vec<u8> {
    let mut grid = PixelGrid32::new();

    let (dx, dy) = match pose {
        BuddyPose::Typing => (0, 0),
        BuddyPose::Waving => (0, PIXEL_WAVING_DY[frame]),
        BuddyPose::Snoozing => (0, if frame < 4 { 1 } else { 2 }),
        BuddyPose::Alarmed => (PIXEL_ALARMED_DX[frame], PIXEL_ALARMED_DY[frame]),
    };

    let x0 = 5 + dx;
    let x1 = 27 + dx;
    let y0 = 8 + dy;
    let y1 = 23 + dy;

    grid.fill_rect(x0, y0, x1, y1, SHELL_BEZEL);
    grid.fill_rect(x0 + 1, y0, x1 - 1, y0 + 2, SHELL_BEZEL_TOP);
    grid.fill_rect(x0 + 2, y0 + 3, x1 - 2, y1 - 2, SHELL_SCREEN);

    let foot_lift = match pose {
        BuddyPose::Waving => i32::from(frame % 2 == 1),
        BuddyPose::Alarmed => i32::from(frame.is_multiple_of(2)),
        _ => 0,
    };
    grid.fill_rect(x0 + 4, y1, x0 + 7, y1 + 2 - foot_lift, SHELL_FEET);
    grid.fill_rect(x1 - 7, y1, x1 - 4, y1 + 2 - foot_lift, SHELL_FEET);

    grid.apply_outline(SHELL_OUTLINE);

    let prompt_color = match pose {
        BuddyPose::Alarmed => SHELL_ALERT_PROMPT,
        BuddyPose::Typing if frame.is_multiple_of(4) => SHELL_PROMPT_BRIGHT,
        _ => SHELL_PROMPT,
    };

    let gx = x0 + 5;
    let gy = y0 + 6;
    grid.set(gx, gy, prompt_color);
    grid.set(gx + 1, gy, prompt_color);
    grid.set(gx + 1, gy + 1, prompt_color);
    grid.set(gx + 2, gy + 1, prompt_color);
    grid.set(gx + 2, gy + 2, prompt_color);
    grid.set(gx + 3, gy + 2, prompt_color);
    grid.set(gx + 1, gy + 3, prompt_color);
    grid.set(gx + 2, gy + 3, prompt_color);
    grid.set(gx, gy + 4, prompt_color);
    grid.set(gx + 1, gy + 4, prompt_color);

    let cursor_on = match pose {
        BuddyPose::Typing => frame < 4,
        BuddyPose::Waving => frame.is_multiple_of(2),
        BuddyPose::Snoozing => frame < 2,
        BuddyPose::Alarmed => true,
    };
    let cursor_color = if cursor_on {
        prompt_color
    } else {
        SHELL_CURSOR_DIM
    };
    grid.fill_rect(gx + 6, gy + 3, gx + 11, gy + 5, cursor_color);

    grid.finish_bgra64(pose, frame)
}

/// Renders the cyan -> blue -> violet 4-point star with orbiting sparkle (`GeminiAntigravity`).
fn render_gemini_star_bgra(pose: BuddyPose, frame: usize) -> Vec<u8> {
    let dim = AGENT_SPRITE_PIXEL_DIM as usize;
    let mut bgra = vec![0u8; dim * dim * BGRA_BYTES_PER_PIXEL];
    let phase = (frame as f32 / FRAME_COUNT_F32) * TAU;
    let sin_p = phase.sin();
    let badge = pose_badge_params(pose, frame);
    let has_badge = pose != BuddyPose::Typing;

    let (dx, dy, pulse) = match pose {
        BuddyPose::Typing => (0.0, sin_p * 1.8, 1.0 + 0.05 * sin_p),
        BuddyPose::Waving => (0.0, SDF_WAVING_DY[frame], 1.04 + 0.04 * sin_p),
        BuddyPose::Snoozing => (0.0, 2.0 + sin_p * 1.0, 0.96 + 0.02 * sin_p),
        BuddyPose::Alarmed => (SDF_ALARMED_DX[frame], SDF_ALARMED_DY[frame], 1.0),
    };
    let cx = CANVAS_CENTER_PX + dx;
    let cy = CANVAS_CENTER_PX + 2.0 + dy;
    let inv_pulse = 1.0 / pulse;

    let orbit_angle = phase - FRAC_PI_6;
    let sparkle_x = orbit_angle.cos() * 19.5;
    let sparkle_y = orbit_angle.sin() * 15.5;
    let sparkle_r = 3.2 + 0.6 * (phase * 2.0).cos();

    let ink_dim = [
        INK_COLOR[0] * badge.luma_scale,
        INK_COLOR[1] * badge.luma_scale,
        INK_COLOR[2] * badge.luma_scale,
    ];

    for py in 0..dim {
        let fy = py as f32 + 0.5;
        let row_base = py * dim * BGRA_BYTES_PER_PIXEL;
        let in_badge_y = has_badge && fy <= BADGE_MAX_Y_PX;

        for px in 0..dim {
            let fx = px as f32 + 0.5;
            let lx = fx - cx;
            let ly = fy - cy;
            let in_badge_box = in_badge_y && fx >= BADGE_MIN_X_PX;

            if lx.abs() > 26.5 && ly.abs() > 26.5 && !in_badge_box {
                continue;
            }

            let mut out_r = 0.0f32;
            let mut out_g = 0.0f32;
            let mut out_b = 0.0f32;
            let mut out_a = 0.0f32;

            let star_d = sd_four_point_star(lx * inv_pulse, ly * inv_pulse, 19.5, 5.4) * pulse;
            let outer_cov = aa_coverage(star_d - SDF_OUTLINE_WIDTH_PX);
            if outer_cov > 0.0 {
                let fill_cov = aa_coverage(star_d);
                let grad_t = ((lx + ly + 32.0) / 64.0).clamp(0.0, 1.0);
                let (mut r, mut g, mut b) = if grad_t < 0.5 {
                    let u = grad_t * 2.0;
                    (
                        lerp(GEMINI_CYAN[0], GEMINI_BLUE[0], u),
                        lerp(GEMINI_CYAN[1], GEMINI_BLUE[1], u),
                        lerp(GEMINI_CYAN[2], GEMINI_BLUE[2], u),
                    )
                } else {
                    let u = (grad_t - 0.5) * 2.0;
                    (
                        lerp(GEMINI_BLUE[0], GEMINI_VIOLET[0], u),
                        lerp(GEMINI_BLUE[1], GEMINI_VIOLET[1], u),
                        lerp(GEMINI_BLUE[2], GEMINI_VIOLET[2], u),
                    )
                };

                let core_glow = (1.0 - (lx * lx + ly * ly).sqrt() / 12.0).clamp(0.0, 1.0) * 0.42;
                r = lerp(r, WHITE_COLOR[0], core_glow) * badge.luma_scale;
                g = lerp(g, WHITE_COLOR[1], core_glow) * badge.luma_scale;
                b = lerp(b, WHITE_COLOR[2], core_glow) * badge.luma_scale;

                let body_r = lerp(ink_dim[0], r, fill_cov);
                let body_g = lerp(ink_dim[1], g, fill_cov);
                let body_b = lerp(ink_dim[2], b, fill_cov);
                composite_over(
                    &mut out_r, &mut out_g, &mut out_b, &mut out_a, body_r, body_g, body_b,
                    outer_cov,
                );
            }

            let sx = lx - sparkle_x;
            let sy = ly - sparkle_y;
            if sx.abs() <= 7.5 && sy.abs() <= 7.5 {
                let sp_d = sd_four_point_star(sx, sy, sparkle_r, sparkle_r * 0.28) + 1.9;
                let sp_outer = aa_coverage(sp_d - 0.9);
                if sp_outer > 0.0 {
                    let sp_fill = aa_coverage(sp_d);
                    let sr = lerp(ink_dim[0], GEMINI_SPARKLE[0] * badge.luma_scale, sp_fill);
                    let sg = lerp(ink_dim[1], GEMINI_SPARKLE[1] * badge.luma_scale, sp_fill);
                    let sb = lerp(ink_dim[2], GEMINI_SPARKLE[2] * badge.luma_scale, sp_fill);
                    composite_over(
                        &mut out_r, &mut out_g, &mut out_b, &mut out_a, sr, sg, sb, sp_outer,
                    );
                }
            }

            if in_badge_box {
                composite_pose_badge(
                    pose,
                    fx,
                    fy,
                    badge.badge_dx,
                    badge.badge_dy,
                    badge.z_alpha,
                    &mut out_r,
                    &mut out_g,
                    &mut out_b,
                    &mut out_a,
                );
            }

            if out_a > 0.0 {
                let off = row_base + px * BGRA_BYTES_PER_PIXEL;
                bgra[off] = to_u8_channel(out_b);
                bgra[off + 1] = to_u8_channel(out_g);
                bgra[off + 2] = to_u8_channel(out_r);
                bgra[off + 3] = to_u8_channel(out_a * CHANNEL_MAX_F32);
            }
        }
    }
    bgra
}

/// Renders the emerald/ice geometric hexagonal knot/cube with rotating highlight (`Codex`).
fn render_codex_knot_bgra(pose: BuddyPose, frame: usize) -> Vec<u8> {
    let dim = AGENT_SPRITE_PIXEL_DIM as usize;
    let mut bgra = vec![0u8; dim * dim * BGRA_BYTES_PER_PIXEL];
    let phase = (frame as f32 / FRAME_COUNT_F32) * TAU;
    let sin_p = phase.sin();
    let cos_p = phase.cos();
    let badge = pose_badge_params(pose, frame);
    let has_badge = pose != BuddyPose::Typing;

    let (dx, dy) = match pose {
        BuddyPose::Typing => (0.0, sin_p * 1.6),
        BuddyPose::Waving => (0.0, SDF_WAVING_DY[frame]),
        BuddyPose::Snoozing => (0.0, 2.0 + sin_p * 0.9),
        BuddyPose::Alarmed => (SDF_ALARMED_DX[frame], SDF_ALARMED_DY[frame]),
    };
    let cx = CANVAS_CENTER_PX + dx;
    let cy = CANVAS_CENTER_PX + 2.0 + dy;

    let ink_dim = [
        INK_COLOR[0] * badge.luma_scale,
        INK_COLOR[1] * badge.luma_scale,
        INK_COLOR[2] * badge.luma_scale,
    ];

    for py in 0..dim {
        let fy = py as f32 + 0.5;
        let row_base = py * dim * BGRA_BYTES_PER_PIXEL;
        let in_badge_y = has_badge && fy <= BADGE_MAX_Y_PX;

        for px in 0..dim {
            let fx = px as f32 + 0.5;
            let lx = fx - cx;
            let ly = fy - cy;
            let in_badge_box = in_badge_y && fx >= BADGE_MIN_X_PX;

            if lx.abs() > 24.5 && ly.abs() > 24.5 && !in_badge_box {
                continue;
            }

            let mut out_r = 0.0f32;
            let mut out_g = 0.0f32;
            let mut out_b = 0.0f32;
            let mut out_a = 0.0f32;

            let hex_d = sd_regular_hexagon(ly, lx, 16.5) - 2.0;
            let outer_cov = aa_coverage(hex_d - SDF_OUTLINE_WIDTH_PX);
            if outer_cov > 0.0 {
                let fill_cov = aa_coverage(hex_d);

                let (base_r, base_g, base_b) = if ly < -lx.abs() * 0.577 {
                    (CODEX_ICE[0], CODEX_ICE[1], CODEX_ICE[2])
                } else if lx < 0.0 {
                    (CODEX_EMERALD[0], CODEX_EMERALD[1], CODEX_EMERALD[2])
                } else {
                    (CODEX_TEAL[0], CODEX_TEAL[1], CODEX_TEAL[2])
                };

                let beam_proj = lx * cos_p + ly * sin_p;
                let sheen = (1.0 - (beam_proj - 6.0).abs() / 10.0).clamp(0.0, 1.0) * 0.48;
                let mut r = lerp(base_r, WHITE_COLOR[0], sheen);
                let mut g = lerp(base_g, WHITE_COLOR[1], sheen);
                let mut b = lerp(base_b, WHITE_COLOR[2], sheen);

                let inner_hex = sd_regular_hexagon(ly, lx, 8.2).abs() - 1.3;
                let spoke_top = sd_segment(lx, ly, 0.0, 0.0, 0.0, 18.0) - 1.15;
                let spoke_l = sd_segment(lx, ly, 0.0, 0.0, -15.6, -9.0) - 1.15;
                let spoke_r = sd_segment(lx, ly, 0.0, 0.0, 15.6, -9.0) - 1.15;
                let knot_groove = inner_hex.min(spoke_top).min(spoke_l).min(spoke_r);
                let groove_cov = aa_coverage(knot_groove) * fill_cov;
                if groove_cov > 0.0 {
                    r = lerp(r, CODEX_DEEP[0], groove_cov * 0.72);
                    g = lerp(g, CODEX_DEEP[1], groove_cov * 0.72);
                    b = lerp(b, CODEX_DEEP[2], groove_cov * 0.72);
                }

                let hub_cov = aa_coverage(sd_circle(lx, ly, 3.6)) * fill_cov;
                if hub_cov > 0.0 {
                    r = lerp(r, WHITE_COLOR[0], hub_cov * 0.85);
                    g = lerp(g, WHITE_COLOR[1], hub_cov * 0.85);
                    b = lerp(b, WHITE_COLOR[2], hub_cov * 0.85);
                }

                r *= badge.luma_scale;
                g *= badge.luma_scale;
                b *= badge.luma_scale;

                let body_r = lerp(ink_dim[0], r, fill_cov);
                let body_g = lerp(ink_dim[1], g, fill_cov);
                let body_b = lerp(ink_dim[2], b, fill_cov);
                composite_over(
                    &mut out_r, &mut out_g, &mut out_b, &mut out_a, body_r, body_g, body_b,
                    outer_cov,
                );
            }

            if in_badge_box {
                composite_pose_badge(
                    pose,
                    fx,
                    fy,
                    badge.badge_dx,
                    badge.badge_dy,
                    badge.z_alpha,
                    &mut out_r,
                    &mut out_g,
                    &mut out_b,
                    &mut out_a,
                );
            }

            if out_a > 0.0 {
                let off = row_base + px * BGRA_BYTES_PER_PIXEL;
                bgra[off] = to_u8_channel(out_b);
                bgra[off + 1] = to_u8_channel(out_g);
                bgra[off + 2] = to_u8_channel(out_r);
                bgra[off + 3] = to_u8_channel(out_a * CHANNEL_MAX_F32);
            }
        }
    }
    bgra
}
