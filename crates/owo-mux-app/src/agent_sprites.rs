use std::f32::consts::{FRAC_PI_6, TAU};

use owo_mux_core::{AGENT_BUDDY_FRAME_COUNT, BuddyPose, DetectedAgentKind};

use crate::standard_pack::OWO_SNOOZING_LUMA_SCALE;

/// Target Retina physical pixel edge length (64x64 BGRA8, 1:1 at 2x scale for 32x32 logical display).
pub const AGENT_SPRITE_PIXEL_DIM: u32 = 64;
/// Canvas center coordinate in pixel space (`32.0` for 64x64).
const CANVAS_CENTER_PX: f32 = 32.0;
/// Anti-aliasing half-band width in pixels (`1.0` px smooth ramp across `[-0.5, +0.5]`).
const AA_HALF_WIDTH_PX: f32 = 0.5;
/// Crisp dark outline stroke thickness around SDF agent bodies in pixels.
const OUTLINE_WIDTH_PX: f32 = 1.5;
/// Dark readability outline stroke thickness around top-right pose badges in pixels.
const GLYPH_OUTLINE_WIDTH_PX: f32 = 1.35;
/// Maximum 8-bit color channel value as `f32` for alpha conversion and clamping.
const CHANNEL_MAX_F32: f32 = 255.0;
/// Small positive threshold avoiding division by zero in compositing and segment SDFs.
const EPSILON_F32: f32 = 1e-6;
/// Minimum X pixel coordinate for evaluating top-right pose badges.
const BADGE_MIN_X_PX: f32 = 38.0;
/// Maximum Y pixel coordinate for evaluating top-right pose badges.
const BADGE_MAX_Y_PX: f32 = 30.0;
/// Signed-distance constants for regular hexagon folding (`-sqrt(3)/2`, `1/2`, `1/sqrt(3)`).
const HEX_FOLD_X: f32 = -0.866_025_4;
/// Y component of regular hexagon normal vector (`sin(30 deg)`).
const HEX_FOLD_Y: f32 = 0.5;
/// Tangent of 30 degrees (`tan(pi/6) = 1/sqrt(3)`) clamping regular hexagon edges.
const HEX_FOLD_TAN: f32 = 0.577_350_26;
/// Dark ink RGB (`#151828`) used for outlines and pose badge borders.
const INK_COLOR: [f32; 3] = [21.0, 24.0, 40.0];
/// Soft white highlight RGB (`#F8FAFC`).
const WHITE_COLOR: [f32; 3] = [248.0, 250.0, 252.0];
/// Warm amber RGB for the `BuddyPose::Waving` `!` badge (`#E3B341`).
const WAVING_AMBER_COLOR: [f32; 3] = [227.0, 179.0, 65.0];
/// Alert coral-red RGB for the `BuddyPose::Alarmed` `?` badge (`#FF6A5C`).
const ALARMED_RED_COLOR: [f32; 3] = [255.0, 106.0, 92.0];
/// Cool periwinkle-white RGB for the drifting `BuddyPose::Snoozing` `z` glyph (`#CBD5E1`).
const SNOOZING_Z_COLOR: [f32; 3] = [203.0, 213.0, 225.0];
/// Satin brass primary chassis RGBA for `OpenCli` (`#C8A86B`).
const OPEN_CLI_BRASS: [u8; 4] = [200, 168, 107, 255];
/// Brass highlight top trim RGBA for `OpenCli` (`#DEC084`).
const OPEN_CLI_BRASS_TOP: [u8; 4] = [222, 192, 132, 255];
/// Deep anodized screen well RGBA for `OpenCli` (`#101113`).
const OPEN_CLI_VISOR: [u8; 4] = [16, 17, 19, 255];
/// Telemetry cyan glyph RGBA for `OpenCli` (`#39C5CF`).
const OPEN_CLI_CYAN: [u8; 4] = [57, 197, 207, 255];
/// Warm white pulse glyph RGBA for `OpenCli` (`#ECEAE4`).
const OPEN_CLI_GLYPH_BRIGHT: [u8; 4] = [236, 234, 228, 255];
/// Alert coral glyph RGBA for `OpenCli` in `BuddyPose::Alarmed` (`#FF6A5C`).
const OPEN_CLI_ALERT: [u8; 4] = [255, 106, 92, 255];
/// Moonlit indigo primary chassis RGBA for `Kimi` (`#6366F1`).
const KIMI_CHASSIS: [u8; 4] = [99, 102, 241, 255];
/// Soft periwinkle highlight top trim RGBA for `Kimi` (`#A5B4FC`).
const KIMI_CHASSIS_TOP: [u8; 4] = [165, 180, 252, 255];
/// Ice-blue visor glyph RGBA for `Kimi` (`#93C5FD`).
const KIMI_GLYPH: [u8; 4] = [147, 197, 253, 255];
/// Logical pixel-art grid edge length upscaled 2x nearest-neighbor for pixel sprites (`ClaudeCode`, `OpenCli`, `Shell`).
const PIXEL_GRID_DIM: usize = 32;
/// Integer upscale factor turning 32x32 pixel grids into crisp 64x64 Retina BGRA8 buffers.
const PIXEL_UPSCALE: usize = 2;
/// Number of BGRA channels per pixel.
const BGRA_BYTES_PER_PIXEL: usize = 4;
/// Number of animation frames per cycle as `f32`.
const FRAME_COUNT_F32: f32 = AGENT_BUDDY_FRAME_COUNT as f32;
/// Frame index in `BuddyPose::Typing` where `ClaudeCode` blinks its pixel eyes.
const CLAUDE_BLINK_FRAME: usize = 6;
/// Local-space bounding-box half-extent in pixels for `GeminiAntigravity` star + orbiting sparkle (`PROG-051`).
const GEMINI_BBOX_HALF_EXTENT_PX: f32 = 27.5;
/// Local-space bounding-box half-extent in pixels for `Codex` hexagonal cube/knot (`PROG-051`).
const CODEX_BBOX_HALF_EXTENT_PX: f32 = 24.5;

/// Dark espresso pixel outline RGBA for `ClaudeCode` (`#261612`).
const CLAUDE_OUTLINE: [u8; 4] = [38, 22, 18, 255];
/// Terracotta coral primary body RGBA for `ClaudeCode` (`#D97757`).
const CLAUDE_BODY: [u8; 4] = [217, 119, 87, 255];
/// Warm top rim highlight RGBA for `ClaudeCode` (`#F09E7E`).
const CLAUDE_HIGHLIGHT: [u8; 4] = [240, 158, 126, 255];
/// Deep terracotta shadow RGBA for `ClaudeCode` legs and belly (`#B05236`).
const CLAUDE_SHADOW: [u8; 4] = [176, 82, 54, 255];
/// Dark pixel eye ink RGBA for `ClaudeCode` (`#1C1210`).
const CLAUDE_EYE: [u8; 4] = [28, 18, 16, 255];
/// Bright eye glint and alarmed sclera RGBA for `ClaudeCode` (`#F8FAFC`).
const CLAUDE_SCLERA: [u8; 4] = [248, 250, 252, 255];

/// Deep charcoal pixel outline RGBA for `Shell` (`#0C121E`).
const SHELL_OUTLINE: [u8; 4] = [12, 18, 30, 255];
/// Slate monitor casing bezel RGBA for `Shell` (`#384458`).
const SHELL_BEZEL: [u8; 4] = [56, 68, 88, 255];
/// Lit top bezel edge highlight RGBA for `Shell` (`#5C6C86`).
const SHELL_BEZEL_TOP: [u8; 4] = [92, 108, 134, 255];
/// Dark CRT terminal screen backdrop RGBA for `Shell` (`#121A2A`).
const SHELL_SCREEN: [u8; 4] = [18, 26, 42, 255];
/// Phosphor mint prompt glyph RGBA for `Shell` (`#34D399`).
const SHELL_PROMPT: [u8; 4] = [52, 211, 153, 255];
/// Bright phosphor pulse prompt RGBA for `Shell` (`#86EFAC`).
const SHELL_PROMPT_BRIGHT: [u8; 4] = [134, 239, 172, 255];
/// Dimmed off-phase cursor RGBA for `Shell` (`#1E5C4A`).
const SHELL_CURSOR_DIM: [u8; 4] = [30, 92, 74, 255];
/// Alert rose prompt glyph RGBA for `Shell` in `BuddyPose::Alarmed` (`#FB7185`).
const SHELL_ALERT_PROMPT: [u8; 4] = [251, 113, 133, 255];
/// Slate terminal buddy feet RGBA for `Shell` (`#4A5870`).
const SHELL_FEET: [u8; 4] = [74, 88, 112, 255];

/// Upper-left cyan gradient stop RGB for `GeminiAntigravity` (`#22D3EE`).
const GEMINI_CYAN: [f32; 3] = [34.0, 211.0, 238.0];
/// Mid-diagonal blue gradient stop RGB for `GeminiAntigravity` (`#3B82F6`).
const GEMINI_BLUE: [f32; 3] = [59.0, 130.0, 246.0];
/// Lower-right violet gradient stop RGB for `GeminiAntigravity` (`#8B5CF6`).
const GEMINI_VIOLET: [f32; 3] = [139.0, 92.0, 246.0];
/// Orbiting ice-cyan mini-sparkle RGB for `GeminiAntigravity` (`#E0F2FE`).
const GEMINI_SPARKLE: [f32; 3] = [224.0, 242.0, 254.0];
/// Upper-left sapphire gradient stop RGB for `GeminiCli` (`#4285F4`).
const GEMINI_CLI_SAPPHIRE: [f32; 3] = [66.0, 133.0, 244.0];
/// Mid-diagonal indigo gradient stop RGB for `GeminiCli` (`#6366F1`).
const GEMINI_CLI_INDIGO: [f32; 3] = [99.0, 102.0, 241.0];
/// Lower-right orchid gradient stop RGB for `GeminiCli` (`#D946EF`).
const GEMINI_CLI_ORCHID: [f32; 3] = [217.0, 70.0, 239.0];
/// Orbiting lavender mini-sparkle RGB for `GeminiCli` (`#F5D0FE`).
const GEMINI_CLI_SPARKLE: [f32; 3] = [245.0, 208.0, 254.0];

/// Top isometric ice-cyan facet RGB for `Codex` (`#CFFAFE`).
const CODEX_ICE: [f32; 3] = [207.0, 250.0, 254.0];
/// Left isometric emerald facet RGB for `Codex` (`#10B981`).
const CODEX_EMERALD: [f32; 3] = [16.0, 185.0, 129.0];
/// Right isometric teal facet RGB for `Codex` (`#0D9488`).
const CODEX_TEAL: [f32; 3] = [13.0, 148.0, 136.0];
/// Deep pine groove RGB tracing `Codex`'s interwoven knot lines (`#065F46`).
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

/// Precomputed pose badge drift and luminance parameters shared by all Pack 2 sprites.
#[derive(Clone, Copy)]
struct PoseBadgeParams {
    /// Horizontal top-right badge drift offset in pixels.
    badge_dx: f32,
    /// Vertical top-right badge bob or drift offset in pixels.
    badge_dy: f32,
    /// Opacity multiplier for drifting `BuddyPose::Snoozing` `z` glyph.
    z_alpha: f32,
    /// RGB luminance multiplier (`1.0` normally, `OWO_SNOOZING_LUMA_SCALE` when snoozing).
    luma_scale: f32,
}

/// Renders one animated Pack 2 `"Agent (Auto)"` icon frame into a 64x64 Retina BGRA8 buffer (`16,384` bytes).
pub fn render_agent_buddy_bgra(
    agent: DetectedAgentKind,
    pose: BuddyPose,
    frame_index: usize,
) -> Vec<u8> {
    let frame = frame_index % AGENT_BUDDY_FRAME_COUNT;
    match agent {
        DetectedAgentKind::ClaudeCode => render_claude_pixel_bgra(pose, frame),
        DetectedAgentKind::GeminiAntigravity => render_gemini_star_bgra(pose, frame, false),
        DetectedAgentKind::GeminiCli => render_gemini_star_bgra(pose, frame, true),
        DetectedAgentKind::Codex => render_codex_knot_bgra(pose, frame),
        DetectedAgentKind::Grok => render_grok_slash_bgra(pose, frame),
        DetectedAgentKind::Kimi => render_open_cli_buddy_bgra(pose, frame, true),
        DetectedAgentKind::OpenCli => render_open_cli_buddy_bgra(pose, frame, false),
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
                luma_scale: OWO_SNOOZING_LUMA_SCALE,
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

/// Shared 64x64 Retina BGRA8 rasterizer compositing a per-pixel sprite sampler with pose badges (`RULE-027`).
fn render_bgra64_with_badge<F>(
    pose: BuddyPose,
    badge: PoseBadgeParams,
    mut sample_pixel: F,
) -> Vec<u8>
where
    F: FnMut(usize, usize, f32, f32, &mut f32, &mut f32, &mut f32, &mut f32),
{
    let dim = AGENT_SPRITE_PIXEL_DIM as usize;
    let mut bgra = vec![0u8; dim * dim * BGRA_BYTES_PER_PIXEL];
    let has_badge = pose != BuddyPose::Typing;

    for py in 0..dim {
        let fy = py as f32 + 0.5;
        let row_base = py * dim * BGRA_BYTES_PER_PIXEL;
        let in_badge_y = has_badge && fy <= BADGE_MAX_Y_PX;

        for px in 0..dim {
            let fx = px as f32 + 0.5;
            let mut out_r = 0.0f32;
            let mut out_g = 0.0f32;
            let mut out_b = 0.0f32;
            let mut out_a = 0.0f32;

            sample_pixel(
                px, py, fx, fy, &mut out_r, &mut out_g, &mut out_b, &mut out_a,
            );

            if in_badge_y && fx >= BADGE_MIN_X_PX {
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

/// Logical 32x32 RGBA pixel canvas used to author crisp pixel-art Pack 2 sprites before 2x Retina upscaling.
struct PixelGrid32 {
    /// Row-major 32x32 RGBA8 pixel buffer.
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
        let badge = pose_badge_params(pose, frame);
        render_bgra64_with_badge(pose, badge, |px, py, _, _, r, g, b, a| {
            let src = self.rgba[(py / PIXEL_UPSCALE) * PIXEL_GRID_DIM + (px / PIXEL_UPSCALE)];
            if src[3] > 0 {
                *r = f32::from(src[0]) * badge.luma_scale;
                *g = f32::from(src[1]) * badge.luma_scale;
                *b = f32::from(src[2]) * badge.luma_scale;
                *a = f32::from(src[3]) / CHANNEL_MAX_F32;
            }
        })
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
        BuddyPose::Typing => match frame % 4 {
            0 => (body_top + 3, body_top + 4),
            1 => (body_top + 2, body_top + 4),
            2 => (body_top + 4, body_top + 3),
            _ => (body_top + 4, body_top + 2),
        },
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
            BuddyPose::Typing => i32::from((frame + leg_idx).is_multiple_of(4)),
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

/// Renders the 4-point star with orbiting sparkle (`GeminiAntigravity` cyan-blue-violet or `GeminiCli` sapphire-indigo-orchid).
fn render_gemini_star_bgra(pose: BuddyPose, frame: usize, is_gemini_cli: bool) -> Vec<u8> {
    let phase = (frame as f32 / FRAME_COUNT_F32) * TAU;
    let sin_p = phase.sin();
    let badge = pose_badge_params(pose, frame);
    let (stop_a, stop_b, stop_c, sparkle_rgb) = if is_gemini_cli {
        (
            GEMINI_CLI_SAPPHIRE,
            GEMINI_CLI_INDIGO,
            GEMINI_CLI_ORCHID,
            GEMINI_CLI_SPARKLE,
        )
    } else {
        (GEMINI_CYAN, GEMINI_BLUE, GEMINI_VIOLET, GEMINI_SPARKLE)
    };

    let (dx, dy, pulse) = match pose {
        BuddyPose::Typing => (0.0, sin_p * 1.8, 1.0 + 0.05 * sin_p),
        BuddyPose::Waving => (0.0, SDF_WAVING_DY[frame], 1.04 + 0.04 * sin_p),
        BuddyPose::Snoozing => (0.0, 2.0 + sin_p * 1.0, 0.96 + 0.02 * sin_p),
        BuddyPose::Alarmed => (SDF_ALARMED_DX[frame], SDF_ALARMED_DY[frame], 1.0),
    };
    let cx = CANVAS_CENTER_PX + dx;
    let cy = CANVAS_CENTER_PX + 2.0 + dy;
    let inv_pulse = 1.0 / pulse;

    let orbit_angle = if is_gemini_cli {
        -phase + FRAC_PI_6
    } else {
        phase - FRAC_PI_6
    };
    let sparkle_x = orbit_angle.cos() * 19.5;
    let sparkle_y = orbit_angle.sin() * 15.5;
    let sparkle_r = 3.2 + 0.6 * (phase * 2.0).cos();

    let ink_dim = [
        INK_COLOR[0] * badge.luma_scale,
        INK_COLOR[1] * badge.luma_scale,
        INK_COLOR[2] * badge.luma_scale,
    ];

    render_bgra64_with_badge(pose, badge, |_, _, fx, fy, out_r, out_g, out_b, out_a| {
        let lx = fx - cx;
        let ly = fy - cy;
        if lx.abs() > GEMINI_BBOX_HALF_EXTENT_PX || ly.abs() > GEMINI_BBOX_HALF_EXTENT_PX {
            return;
        }

        let star_d = sd_four_point_star(lx * inv_pulse, ly * inv_pulse, 19.5, 5.4) * pulse;
        let outer_cov = aa_coverage(star_d - OUTLINE_WIDTH_PX);
        if outer_cov > 0.0 {
            let fill_cov = aa_coverage(star_d);
            let grad_t = ((lx + ly + 32.0) / 64.0).clamp(0.0, 1.0);
            let (mut r, mut g, mut b) = if grad_t < 0.5 {
                let u = grad_t * 2.0;
                (
                    lerp(stop_a[0], stop_b[0], u),
                    lerp(stop_a[1], stop_b[1], u),
                    lerp(stop_a[2], stop_b[2], u),
                )
            } else {
                let u = (grad_t - 0.5) * 2.0;
                (
                    lerp(stop_b[0], stop_c[0], u),
                    lerp(stop_b[1], stop_c[1], u),
                    lerp(stop_b[2], stop_c[2], u),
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
                out_r, out_g, out_b, out_a, body_r, body_g, body_b, outer_cov,
            );
        }

        let sx = lx - sparkle_x;
        let sy = ly - sparkle_y;
        if sx.abs() <= 7.5 && sy.abs() <= 7.5 {
            let sp_d = sd_four_point_star(sx, sy, sparkle_r, sparkle_r * 0.28) + 1.9;
            let sp_outer = aa_coverage(sp_d - 0.9);
            if sp_outer > 0.0 {
                let sp_fill = aa_coverage(sp_d);
                let sr = lerp(ink_dim[0], sparkle_rgb[0] * badge.luma_scale, sp_fill);
                let sg = lerp(ink_dim[1], sparkle_rgb[1] * badge.luma_scale, sp_fill);
                let sb = lerp(ink_dim[2], sparkle_rgb[2] * badge.luma_scale, sp_fill);
                composite_over(out_r, out_g, out_b, out_a, sr, sg, sb, sp_outer);
            }
        }
    })
}

/// Renders the emerald/ice geometric hexagonal knot/cube with rotating highlight (`Codex`).
fn render_codex_knot_bgra(pose: BuddyPose, frame: usize) -> Vec<u8> {
    let phase = (frame as f32 / FRAME_COUNT_F32) * TAU;
    let sin_p = phase.sin();
    let cos_p = phase.cos();
    let badge = pose_badge_params(pose, frame);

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

    render_bgra64_with_badge(pose, badge, |_, _, fx, fy, out_r, out_g, out_b, out_a| {
        let lx = fx - cx;
        let ly = fy - cy;
        if lx.abs() > CODEX_BBOX_HALF_EXTENT_PX || ly.abs() > CODEX_BBOX_HALF_EXTENT_PX {
            return;
        }

        let hex_d = sd_regular_hexagon(ly, lx, 16.5) - 2.0;
        let outer_cov = aa_coverage(hex_d - OUTLINE_WIDTH_PX);
        if outer_cov <= 0.0 {
            return;
        }
        let fill_cov = aa_coverage(hex_d);

        let (base_r, base_g, base_b) = if ly < -lx.abs() * HEX_FOLD_TAN {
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
            out_r, out_g, out_b, out_a, body_r, body_g, body_b, outer_cov,
        );
    })
}

/// Renders the xAI Grok Build orbital slash mark (`Grok`: dark obsidian disc with silver ring and bright diagonal slash).
fn render_grok_slash_bgra(pose: BuddyPose, frame: usize) -> Vec<u8> {
    const GROK_CORE: [f32; 3] = [34.0 / 255.0, 38.0 / 255.0, 48.0 / 255.0];
    const GROK_SILVER: [f32; 3] = [212.0 / 255.0, 220.0 / 255.0, 234.0 / 255.0];
    const GROK_GLOW: [f32; 3] = [248.0 / 255.0, 250.0 / 255.0, 1.0];

    let phase = (frame as f32 / FRAME_COUNT_F32) * TAU;
    let sin_p = phase.sin();
    let cos_p = phase.cos();
    let badge = pose_badge_params(pose, frame);

    let (dx, dy) = match pose {
        BuddyPose::Typing => (0.0, sin_p * 1.5),
        BuddyPose::Waving => (0.0, SDF_WAVING_DY[frame]),
        BuddyPose::Snoozing => (0.0, 2.0 + sin_p * 0.8),
        BuddyPose::Alarmed => (SDF_ALARMED_DX[frame], SDF_ALARMED_DY[frame]),
    };
    let cx = CANVAS_CENTER_PX + dx;
    let cy = CANVAS_CENTER_PX + 2.0 + dy;

    let ink_dim = [
        INK_COLOR[0] * badge.luma_scale,
        INK_COLOR[1] * badge.luma_scale,
        INK_COLOR[2] * badge.luma_scale,
    ];

    render_bgra64_with_badge(pose, badge, |_, _, fx, fy, out_r, out_g, out_b, out_a| {
        let lx = fx - cx;
        let ly = fy - cy;
        if lx.abs() > CODEX_BBOX_HALF_EXTENT_PX || ly.abs() > CODEX_BBOX_HALF_EXTENT_PX {
            return;
        }

        let disc_d = sd_circle(lx, ly, 16.5);
        let slash_d = sd_segment(lx, ly, -12.5, 13.5, 13.5, -13.5) - 2.3;
        let shape_d = disc_d.min(slash_d);
        let outer_cov = aa_coverage(shape_d - OUTLINE_WIDTH_PX);
        if outer_cov <= 0.0 {
            return;
        }
        let fill_cov = aa_coverage(shape_d);

        let beam = ((lx * cos_p + ly * sin_p) * 0.06 + 0.5).clamp(0.0, 1.0);
        let mut r = lerp(GROK_CORE[0], GROK_SILVER[0], beam * 0.22);
        let mut g = lerp(GROK_CORE[1], GROK_SILVER[1], beam * 0.22);
        let mut b = lerp(GROK_CORE[2], GROK_SILVER[2], beam * 0.22);

        let ring_d = (sd_circle(lx, ly, 11.2)).abs() - 2.1;
        let ring_cov = aa_coverage(ring_d) * aa_coverage(disc_d);
        if ring_cov > 0.0 {
            r = lerp(r, GROK_SILVER[0], ring_cov * 0.9);
            g = lerp(g, GROK_SILVER[1], ring_cov * 0.9);
            b = lerp(b, GROK_SILVER[2], ring_cov * 0.9);
        }

        let slash_cov = aa_coverage(slash_d);
        if slash_cov > 0.0 {
            r = lerp(r, GROK_GLOW[0], slash_cov);
            g = lerp(g, GROK_GLOW[1], slash_cov);
            b = lerp(b, GROK_GLOW[2], slash_cov);
        }

        r *= badge.luma_scale;
        g *= badge.luma_scale;
        b *= badge.luma_scale;

        let body_r = lerp(ink_dim[0], r, fill_cov);
        let body_g = lerp(ink_dim[1], g, fill_cov);
        let body_b = lerp(ink_dim[2], b, fill_cov);
        composite_over(
            out_r, out_g, out_b, out_a, body_r, body_g, body_b, outer_cov,
        );
    })
}

/// Renders the open-source CLI / Kimi pixel companion (brass/cyan for `OpenCli`, moonlit indigo for `Kimi`).
fn render_open_cli_buddy_bgra(pose: BuddyPose, frame: usize, kimi: bool) -> Vec<u8> {
    let mut grid = PixelGrid32::new();
    let (chassis, chassis_top, glyph_base) = if kimi {
        (KIMI_CHASSIS, KIMI_CHASSIS_TOP, KIMI_GLYPH)
    } else {
        (OPEN_CLI_BRASS, OPEN_CLI_BRASS_TOP, OPEN_CLI_CYAN)
    };
    let (dx, dy) = match pose {
        BuddyPose::Typing => (
            0,
            if matches!(frame, 2 | 3 | 6 | 7) {
                -1
            } else {
                0
            },
        ),
        BuddyPose::Waving => (0, PIXEL_WAVING_DY[frame]),
        BuddyPose::Snoozing => (0, if frame < 4 { 1 } else { 2 }),
        BuddyPose::Alarmed => (PIXEL_ALARMED_DX[frame], PIXEL_ALARMED_DY[frame]),
    };

    let x0 = 6 + dx;
    let x1 = 26 + dx;
    let y0 = 9 + dy;
    let y1 = 23 + dy;

    let antenna_bob = i32::from(pose == BuddyPose::Typing && frame.is_multiple_of(2));
    grid.fill_rect(x0 + 3, y0 - 3 + antenna_bob, x0 + 5, y0, chassis);
    grid.fill_rect(
        x1 - 5,
        y0 - 3 + (1 - antenna_bob),
        x1 - 3,
        y0,
        chassis,
    );

    grid.fill_rect(x0, y0, x1, y1, chassis);
    grid.fill_rect(x0 + 1, y0, x1 - 1, y0 + 2, chassis_top);
    grid.fill_rect(x0 + 2, y0 + 3, x1 - 2, y1 - 2, OPEN_CLI_VISOR);

    let foot_lift = match pose {
        BuddyPose::Waving => i32::from(frame % 2 == 1),
        BuddyPose::Alarmed => i32::from(frame.is_multiple_of(2)),
        _ => 0,
    };
    grid.fill_rect(x0 + 4, y1, x0 + 7, y1 + 2 - foot_lift, chassis);
    grid.fill_rect(x1 - 7, y1, x1 - 4, y1 + 2 - foot_lift, chassis);

    grid.apply_outline(SHELL_OUTLINE);

    let glyph = match pose {
        BuddyPose::Alarmed => OPEN_CLI_ALERT,
        BuddyPose::Typing if frame.is_multiple_of(4) => OPEN_CLI_GLYPH_BRIGHT,
        _ => glyph_base,
    };
    let gy = y0 + 6;
    let lx = x0 + 4;
    grid.set(lx + 2, gy, glyph);
    grid.set(lx + 1, gy + 1, glyph);
    grid.set(lx, gy + 2, glyph);
    grid.set(lx + 1, gy + 3, glyph);
    grid.set(lx + 2, gy + 4, glyph);

    let rx = x1 - 7;
    grid.set(rx, gy, glyph);
    grid.set(rx + 1, gy + 1, glyph);
    grid.set(rx + 2, gy + 2, glyph);
    grid.set(rx + 1, gy + 3, glyph);
    grid.set(rx, gy + 4, glyph);

    let mid_x = (x0 + x1) / 2;
    if pose != BuddyPose::Snoozing || frame < 4 {
        grid.set(mid_x, gy + 1, glyph);
        grid.set(mid_x - 1, gy + 2, glyph);
        grid.set(mid_x - 1, gy + 3, glyph);
    }

    grid.finish_bgra64(pose, frame)
}

/// Composites crisp pose status badges in the top-right quadrant (`!` amber, `z` drifting, `?` coral-red).
#[allow(clippy::too_many_arguments)]
#[inline]
fn composite_pose_badge(
    pose: BuddyPose,
    fx: f32,
    fy: f32,
    badge_dx: f32,
    badge_dy: f32,
    z_alpha: f32,
    out_r: &mut f32,
    out_g: &mut f32,
    out_b: &mut f32,
    out_a: &mut f32,
) {
    match pose {
        BuddyPose::Typing => {}
        BuddyPose::Waving => {
            let bx = fx - (54.5 + badge_dx);
            let by = fy - (14.2 + badge_dy);
            if bx.abs() > 5.0 || !(-11.5..=11.0).contains(&by) {
                return;
            }
            let stem = sd_segment(bx, by, 0.0, -7.2, 0.0, 1.8) - 2.1;
            let dot = sd_circle(bx, by - 6.6, 2.1);
            let d = stem.min(dot);
            composite_outlined_glyph(d, WAVING_AMBER_COLOR, 1.0, out_r, out_g, out_b, out_a);
        }
        BuddyPose::Snoozing => {
            let bx = fx - (49.5 + badge_dx);
            let by = fy - (15.5 + badge_dy);
            if bx.abs() > 7.8 || by.abs() > 7.6 {
                return;
            }
            let top = sd_segment(bx, by, -4.0, -3.8, 4.0, -3.8);
            let diag = sd_segment(bx, by, 4.0, -3.8, -4.0, 3.8);
            let bot = sd_segment(bx, by, -4.0, 3.8, 4.0, 3.8);
            let d = top.min(diag).min(bot) - 1.35;
            composite_outlined_glyph(d, SNOOZING_Z_COLOR, z_alpha, out_r, out_g, out_b, out_a);
        }
        BuddyPose::Alarmed => {
            let bx = fx - (51.8 + badge_dx);
            let by = fy - (14.2 + badge_dy);
            if bx.abs() > 8.5 || !(-11.2..=11.5).contains(&by) {
                return;
            }
            let hook = sd_question_hook_arc(bx, by + 3.2, 4.0) - 1.85;
            let stem = sd_segment(bx, by, 0.2, 0.8, 0.2, 3.0) - 1.85;
            let neck = sd_segment(bx, by, 3.6, -1.8, 0.2, 0.8) - 1.85;
            let dot = sd_circle(bx - 0.2, by - 7.0, 2.0);
            let d = hook.min(stem).min(neck).min(dot);
            composite_outlined_glyph(d, ALARMED_RED_COLOR, 1.0, out_r, out_g, out_b, out_a);
        }
    }
}

/// Continuous Euclidean distance to the 270-degree top-and-right circular hook arc of `?` centered at the origin.
#[inline]
fn sd_question_hook_arc(x: f32, y: f32, radius: f32) -> f32 {
    if y <= 0.0 || x >= 0.0 {
        sd_circle(x, y, radius).abs()
    } else {
        let d_left = ((x + radius) * (x + radius) + y * y).sqrt();
        let d_bottom = (x * x + (y - radius) * (y - radius)).sqrt();
        d_left.min(d_bottom)
    }
}

/// Composites an anti-aliased glyph with dark readability outline over the current pixel.
#[inline]
fn composite_outlined_glyph(
    sdf: f32,
    fill_rgb: [f32; 3],
    opacity: f32,
    out_r: &mut f32,
    out_g: &mut f32,
    out_b: &mut f32,
    out_a: &mut f32,
) {
    let outer_cov = aa_coverage(sdf - GLYPH_OUTLINE_WIDTH_PX) * opacity;
    if outer_cov <= 0.0 {
        return;
    }
    let fill_cov = aa_coverage(sdf);
    let r = lerp(INK_COLOR[0], fill_rgb[0], fill_cov);
    let g = lerp(INK_COLOR[1], fill_rgb[1], fill_cov);
    let b = lerp(INK_COLOR[2], fill_rgb[2], fill_cov);
    composite_over(out_r, out_g, out_b, out_a, r, g, b, outer_cov);
}

/// Converts signed distance (pixels, negative inside) to `[0.0, 1.0]` analytical anti-aliased coverage.
#[inline]
fn aa_coverage(sdf: f32) -> f32 {
    (AA_HALF_WIDTH_PX - sdf).clamp(0.0, 1.0)
}

/// Straight-alpha Porter-Duff `source-over` compositing onto an accumulated pixel.
#[inline]
#[allow(clippy::too_many_arguments)]
fn composite_over(
    dst_r: &mut f32,
    dst_g: &mut f32,
    dst_b: &mut f32,
    dst_a: &mut f32,
    src_r: f32,
    src_g: f32,
    src_b: f32,
    src_a: f32,
) {
    if src_a <= 0.0 {
        return;
    }
    let inv = 1.0 - src_a;
    let new_a = src_a + *dst_a * inv;
    if new_a > EPSILON_F32 {
        let dst_weight = *dst_a * inv;
        *dst_r = (src_r * src_a + *dst_r * dst_weight) / new_a;
        *dst_g = (src_g * src_a + *dst_g * dst_weight) / new_a;
        *dst_b = (src_b * src_a + *dst_b * dst_weight) / new_a;
        *dst_a = new_a;
    }
}

/// Linearly interpolates between `a` and `b` by `t`.
#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Clamps and rounds a floating-point channel `[0.0, 255.0]` to `u8`.
#[inline]
fn to_u8_channel(value: f32) -> u8 {
    value.clamp(0.0, CHANNEL_MAX_F32).round() as u8
}

/// Signed distance to a circle of radius `r` centered at the origin.
#[inline]
fn sd_circle(x: f32, y: f32, r: f32) -> f32 {
    (x * x + y * y).sqrt() - r
}

/// Signed distance to a regular flat-top hexagon with apothem `r`.
#[inline]
fn sd_regular_hexagon(x: f32, y: f32, r: f32) -> f32 {
    let mut px = x.abs();
    let mut py = y.abs();
    let dot = (HEX_FOLD_X * px + HEX_FOLD_Y * py).min(0.0);
    px -= 2.0 * dot * HEX_FOLD_X;
    py -= 2.0 * dot * HEX_FOLD_Y;
    px -= px.clamp(-HEX_FOLD_TAN * r, HEX_FOLD_TAN * r);
    py -= r;
    (px * px + py * py).sqrt() * py.signum()
}

/// Signed distance to a plump concave 4-point star with outer reach `outer` and inner waist `waist`.
#[inline]
fn sd_four_point_star(x: f32, y: f32, outer: f32, waist: f32) -> f32 {
    let ax = x.abs();
    let ay = y.abs();
    let (px, py) = if ax > ay { (ax, ay) } else { (ay, ax) };
    let dx = px - outer;
    let dy = py;
    let ex = waist - outer;
    let ey = waist;
    let t = ((dx * ex + dy * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
    let cx = dx - ex * t;
    let cy = dy - ey * t;
    let dist = (cx * cx + cy * cy).sqrt();
    let cross = dx * ey - dy * ex;
    let signed = if cross < 0.0 { -dist } else { dist };
    signed - 2.4
}

/// Signed distance to a line segment from `(ax, ay)` to `(bx, by)`.
#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > EPSILON_F32 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}
