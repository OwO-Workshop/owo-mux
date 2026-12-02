use std::f32::consts::{FRAC_PI_4, TAU};

use code_buddy_core::{BuddyPose, STANDARD_BUDDY_FRAME_COUNT, StandardBuddy};

/// Target Retina physical pixel edge length (64x64 BGRA8, 1:1 at 2x scale for 32x32 logical display).
pub const STANDARD_SPRITE_PIXEL_DIM: u32 = 64;
/// Number of BGRA channels per pixel.
const BGRA_BYTES_PER_PIXEL: usize = 4;
/// Canvas center coordinate in pixel space (`32.0` for 64x64).
const CANVAS_CENTER_PX: f32 = 32.0;
/// Anti-aliasing half-band width in pixels (`1.0` px smooth ramp across `[-0.5, +0.5]`).
const AA_HALF_WIDTH_PX: f32 = 0.5;
/// Crisp dark outline stroke thickness around companion bodies in pixels.
const OUTLINE_WIDTH_PX: f32 = 1.5;
/// Snoozing pose RGB dimming multiplier (~62% luminance so active Buddies pop).
const SNOOZING_LUMA_SCALE: f32 = 0.62;
/// Frame index in `BuddyPose::Typing` where the companion performs a natural eye blink.
const TYPING_BLINK_FRAME: usize = 6;
/// Number of animation frames per cycle as `f32`.
const FRAME_COUNT_F32: f32 = STANDARD_BUDDY_FRAME_COUNT as f32;

/// Dark ink RGBA used for eyes, mouths, and body outlines (`#151828`).
const INK_COLOR: [f32; 3] = [21.0, 24.0, 40.0];
/// Soft white highlight / sclera RGB (`#F8FAFC`).
const WHITE_COLOR: [f32; 3] = [248.0, 250.0, 252.0];
/// Warm amber RGB for the `BuddyPose::Waving` `!` badge (`#FBBF24`).
const WAVING_AMBER_COLOR: [f32; 3] = [251.0, 191.0, 36.0];
/// Alert-red RGB for the `BuddyPose::Alarmed` `?` badge (`#F85656`).
const ALARMED_RED_COLOR: [f32; 3] = [248.0, 86.0, 86.0];
/// Cool periwinkle-white RGB for the drifting `BuddyPose::Snoozing` `z` glyph (`#CBD5E1`).
const SNOOZING_Z_COLOR: [f32; 3] = [203.0, 213.0, 225.0];

/// Per-frame vertical bounce offsets (px) for `BuddyPose::Waving`.
const WAVING_HOP_DY: [f32; STANDARD_BUDDY_FRAME_COUNT] =
    [0.5, -4.5, -5.5, -3.0, 0.5, -4.0, -5.0, -2.5];
/// Per-frame horizontal squash/stretch factors for `BuddyPose::Waving`.
const WAVING_SCALE_X: [f32; STANDARD_BUDDY_FRAME_COUNT] =
    [1.06, 0.95, 0.96, 1.0, 1.05, 0.96, 0.97, 1.0];
/// Per-frame vertical squash/stretch factors for `BuddyPose::Waving`.
const WAVING_SCALE_Y: [f32; STANDARD_BUDDY_FRAME_COUNT] =
    [0.94, 1.05, 1.04, 1.0, 0.95, 1.04, 1.03, 1.0];
/// Per-frame horizontal shake offsets (px) for `BuddyPose::Alarmed`.
const ALARMED_SHAKE_DX: [f32; STANDARD_BUDDY_FRAME_COUNT] =
    [-3.2, 3.2, -2.8, 2.8, -3.0, 3.0, -2.2, 2.2];
/// Per-frame vertical jitter offsets (px) for `BuddyPose::Alarmed`.
const ALARMED_SHAKE_DY: [f32; STANDARD_BUDDY_FRAME_COUNT] =
    [0.0, -1.4, 0.6, -1.2, 0.0, -1.4, 0.5, -0.8];

/// Top/bottom gradient palette plus accent rim tint for a `StandardBuddy` companion.
#[derive(Clone, Copy)]
struct BuddyPalette {
    /// Upper gradient stop RGB (`0.0..=255.0`).
    top: [f32; 3],
    /// Lower gradient stop RGB (`0.0..=255.0`).
    bottom: [f32; 3],
    /// Secondary detail accent RGB (orbital ring, cube facet, etc.).
    accent: [f32; 3],
    /// Blush cheek RGB blended subtly in friendly poses.
    cheek: [f32; 3],
}

/// Precomputed per-frame animation state avoiding per-pixel trigonometry.
#[derive(Clone, Copy)]
struct FrameTransform {
    /// Body center X in 64x64 pixel space.
    cx: f32,
    /// Body center Y in 64x64 pixel space.
    cy: f32,
    /// Inverse horizontal scale (`1.0 / scale_x`) applied to SDF coordinates.
    inv_sx: f32,
    /// Inverse vertical scale (`1.0 / scale_y`) applied to SDF coordinates.
    inv_sy: f32,
    /// Minimum scale factor normalizing signed distance back to pixel units for anti-aliasing.
    dist_scale: f32,
    /// Cosine of gentle companion tilt angle.
    cos_tilt: f32,
    /// Sine of gentle companion tilt angle.
    sin_tilt: f32,
    /// Normalized animation phase `[0.0, TAU)`.
    phase: f32,
    /// Pose-specific badge vertical bob or drift offset in pixels.
    badge_dx: f32,
    /// Pose-specific badge vertical offset in pixels.
    badge_dy: f32,
    /// Opacity multiplier for drifting `Snoozing` `z` glyph.
    z_alpha: f32,
    /// RGB luminance multiplier (`1.0` normally, dimmed for `Snoozing`).
    luma_scale: f32,
    /// Whether `Typing` eyes are blinking on this frame.
    is_blinking: bool,
    /// Orbiting satellite angle for `StandardBuddy::Orbit`.
    orbit_cos: f32,
    /// Orbiting satellite sine angle for `StandardBuddy::Orbit`.
    orbit_sin: f32,
}

/// Renders one animated `StandardBuddy` companion frame directly into a 64x64 Retina BGRA8 buffer (`16,384` bytes).
pub fn render_standard_buddy_bgra(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
) -> Vec<u8> {
    let dim = STANDARD_SPRITE_PIXEL_DIM as usize;
    let mut bgra = vec![0u8; dim * dim * BGRA_BYTES_PER_PIXEL];
    let frame = frame_index % STANDARD_BUDDY_FRAME_COUNT;
    let palette = palette_for(buddy);
    let tf = build_frame_transform(buddy, pose, frame);

    let has_orbit_ring = buddy == StandardBuddy::Orbit;
    let has_cube_facet = buddy == StandardBuddy::Cube;
    let show_cheeks = matches!(pose, BuddyPose::Typing | BuddyPose::Waving);

    for py in 0..dim {
        let fy = py as f32 + 0.5;
        let row_base = py * dim * BGRA_BYTES_PER_PIXEL;
        for px in 0..dim {
            let fx = px as f32 + 0.5;

            let mut out_r = 0.0f32;
            let mut out_g = 0.0f32;
            let mut out_b = 0.0f32;
            let mut out_a = 0.0f32;

            let dx = fx - tf.cx;
            let dy = fy - tf.cy;
            let lx = (dx * tf.cos_tilt + dy * tf.sin_tilt) * tf.inv_sx;
            let ly = (-dx * tf.sin_tilt + dy * tf.cos_tilt) * tf.inv_sy;

            if has_orbit_ring {
                let ring_d = sd_orbit_ring(lx, ly);
                let ring_cov = aa_coverage(ring_d);
                if ring_cov > 0.0 && ly < 0.0 {
                    composite_over(
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                        palette.accent[0] * tf.luma_scale,
                        palette.accent[1] * tf.luma_scale,
                        palette.accent[2] * tf.luma_scale,
                        ring_cov * 0.85,
                    );
                }
            }

            let body_sdf = companion_body_sdf(buddy, lx, ly, tf.phase) * tf.dist_scale;
            let outer_cov = aa_coverage(body_sdf - OUTLINE_WIDTH_PX);
            if outer_cov > 0.0 {
                let fill_cov = aa_coverage(body_sdf);
                let grad_t = ((ly + 20.0) / 40.0).clamp(0.0, 1.0);
                let mut r = lerp(palette.top[0], palette.bottom[0], grad_t);
                let mut g = lerp(palette.top[1], palette.bottom[1], grad_t);
                let mut b = lerp(palette.top[2], palette.bottom[2], grad_t);

                if has_cube_facet && ly < -9.0 && lx.abs() < 14.5 {
                    let facet_t = ((-9.0 - ly) / 8.0).clamp(0.0, 1.0) * 0.35;
                    r = lerp(r, palette.accent[0], facet_t);
                    g = lerp(g, palette.accent[1], facet_t);
                    b = lerp(b, palette.accent[2], facet_t);
                }

                let spec_d = sd_ellipse(lx + 4.5, ly + 10.5, 7.5, 3.2);
                let spec_cov = aa_coverage(spec_d) * 0.24 * fill_cov;
                r = lerp(r, WHITE_COLOR[0], spec_cov);
                g = lerp(g, WHITE_COLOR[1], spec_cov);
                b = lerp(b, WHITE_COLOR[2], spec_cov);

                if show_cheeks {
                    let cheek_d = sd_circle(lx.abs() - 8.5, ly - 2.6, 2.7);
                    let cheek_cov = aa_coverage(cheek_d) * 0.38 * fill_cov;
                    r = lerp(r, palette.cheek[0], cheek_cov);
                    g = lerp(g, palette.cheek[1], cheek_cov);
                    b = lerp(b, palette.cheek[2], cheek_cov);
                }

                r *= tf.luma_scale;
                g *= tf.luma_scale;
                b *= tf.luma_scale;

                let outline_r = INK_COLOR[0] * tf.luma_scale;
                let outline_g = INK_COLOR[1] * tf.luma_scale;
                let outline_b = INK_COLOR[2] * tf.luma_scale;
                let body_r = lerp(outline_r, r, fill_cov);
                let body_g = lerp(outline_g, g, fill_cov);
                let body_b = lerp(outline_b, b, fill_cov);

                composite_over(
                    &mut out_r, &mut out_g, &mut out_b, &mut out_a, body_r, body_g, body_b,
                    outer_cov,
                );

                if fill_cov > 0.05 {
                    let face_y_offset = match buddy {
                        StandardBuddy::Cloud => 2.0,
                        StandardBuddy::Ghost => -1.5,
                        _ => 0.0,
                    };
                    let flx = lx;
                    let fly = ly - face_y_offset;
                    composite_face(
                        pose,
                        tf.is_blinking,
                        tf.luma_scale,
                        flx,
                        fly,
                        fill_cov,
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                    );
                }
            }

            if has_orbit_ring {
                let ring_d = sd_orbit_ring(lx, ly);
                let ring_cov = aa_coverage(ring_d);
                if ring_cov > 0.0 && ly >= 0.0 {
                    composite_over(
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                        palette.accent[0] * tf.luma_scale,
                        palette.accent[1] * tf.luma_scale,
                        palette.accent[2] * tf.luma_scale,
                        ring_cov * 0.92,
                    );
                }
                let sat_x = tf.orbit_cos * 21.5;
                let sat_y = tf.orbit_sin * 7.8 + sat_x * 0.28;
                let sat_d = sd_circle(lx - sat_x, ly - sat_y, 2.7);
                let sat_cov = aa_coverage(sat_d);
                if sat_cov > 0.0 {
                    composite_over(
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                        WHITE_COLOR[0] * tf.luma_scale,
                        WHITE_COLOR[1] * tf.luma_scale,
                        WHITE_COLOR[2] * tf.luma_scale,
                        sat_cov,
                    );
                }
            }

            if fx >= 34.0 && fy <= 32.0 {
                composite_pose_badge(
                    pose,
                    fx,
                    fy,
                    tf.badge_dx,
                    tf.badge_dy,
                    tf.z_alpha,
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
                bgra[off + 3] = to_u8_channel(out_a * 255.0);
            }
        }
    }

    bgra
}

/// Returns the distinct gradient and accent palette for each `StandardBuddy`.
const fn palette_for(buddy: StandardBuddy) -> BuddyPalette {
    match buddy {
        StandardBuddy::Squircle => BuddyPalette {
            top: [129.0, 140.0, 248.0],
            bottom: [79.0, 70.0, 229.0],
            accent: [199.0, 210.0, 254.0],
            cheek: [244.0, 114.0, 182.0],
        },
        StandardBuddy::Pill => BuddyPalette {
            top: [52.0, 211.0, 153.0],
            bottom: [5.0, 150.0, 105.0],
            accent: [167.0, 243.0, 208.0],
            cheek: [251.0, 146.0, 60.0],
        },
        StandardBuddy::Spark => BuddyPalette {
            top: [252.0, 211.0, 77.0],
            bottom: [234.0, 88.0, 12.0],
            accent: [254.0, 243.0, 199.0],
            cheek: [244.0, 63.0, 94.0],
        },
        StandardBuddy::Hex => BuddyPalette {
            top: [56.0, 189.0, 248.0],
            bottom: [2.0, 132.0, 199.0],
            accent: [186.0, 230.0, 253.0],
            cheek: [244.0, 114.0, 182.0],
        },
        StandardBuddy::Cloud => BuddyPalette {
            top: [186.0, 216.0, 255.0],
            bottom: [96.0, 165.0, 250.0],
            accent: [239.0, 246.0, 255.0],
            cheek: [249.0, 168.0, 212.0],
        },
        StandardBuddy::Cube => BuddyPalette {
            top: [251.0, 113.0, 133.0],
            bottom: [225.0, 29.0, 72.0],
            accent: [255.0, 205.0, 210.0],
            cheek: [253.0, 224.0, 71.0],
        },
        StandardBuddy::Orbit => BuddyPalette {
            top: [192.0, 132.0, 252.0],
            bottom: [124.0, 58.0, 237.0],
            accent: [233.0, 213.0, 255.0],
            cheek: [244.0, 114.0, 182.0],
        },
        StandardBuddy::Ghost => BuddyPalette {
            top: [94.0, 234.0, 212.0],
            bottom: [13.0, 148.0, 136.0],
            accent: [204.0, 251.0, 241.0],
            cheek: [251.0, 113.0, 133.0],
        },
    }
}

/// Precomputes pose transform, squash/stretch, tilt, blink state, and badge drift for `frame`.
fn build_frame_transform(buddy: StandardBuddy, pose: BuddyPose, frame: usize) -> FrameTransform {
    let phase = (frame as f32 / FRAME_COUNT_F32) * TAU;
    let sin_p = phase.sin();
    let cos_p = phase.cos();

    let (dx, dy, sx, sy, tilt_rad, luma_scale, badge_dx, badge_dy, z_alpha) = match pose {
        BuddyPose::Typing => {
            let hover_y = sin_p * 2.1;
            let breathe = cos_p * 0.03;
            let tilt = if buddy == StandardBuddy::Pill {
                -0.14 + sin_p * 0.08
            } else {
                sin_p * 0.045
            };
            (
                0.0,
                hover_y,
                1.0 - breathe,
                1.0 + breathe,
                tilt,
                1.0,
                0.0,
                0.0,
                0.0,
            )
        }
        BuddyPose::Waving => {
            let hop_dy = WAVING_HOP_DY[frame];
            let sx = WAVING_SCALE_X[frame];
            let sy = WAVING_SCALE_Y[frame];
            let tilt = sin_p * 0.09;
            let mark_bob = if frame.is_multiple_of(2) { 0.0 } else { -1.6 };
            (0.0, hop_dy, sx, sy, tilt, 1.0, 0.0, mark_bob, 0.0)
        }
        BuddyPose::Snoozing => {
            let sway_y = 2.0 + sin_p * 1.1;
            let drift_progress = frame as f32 / FRAME_COUNT_F32;
            let z_dx = drift_progress * 4.5;
            let z_dy = -drift_progress * 5.5;
            let z_alpha = (1.0 - (drift_progress - 0.35).abs() * 0.9).clamp(0.55, 1.0);
            (
                0.0,
                sway_y,
                1.02,
                0.97,
                -0.05 + sin_p * 0.02,
                SNOOZING_LUMA_SCALE,
                z_dx,
                z_dy,
                z_alpha,
            )
        }
        BuddyPose::Alarmed => {
            let shake_dx = ALARMED_SHAKE_DX[frame];
            let shake_dy = ALARMED_SHAKE_DY[frame];
            let tilt = if frame.is_multiple_of(2) { -0.08 } else { 0.08 };
            let mark_bob = if frame.is_multiple_of(2) { -1.2 } else { 0.8 };
            (
                shake_dx, shake_dy, 0.98, 1.02, tilt, 1.0, 0.0, mark_bob, 0.0,
            )
        }
    };

    let orbit_angle = phase + FRAC_PI_4;
    FrameTransform {
        cx: CANVAS_CENTER_PX + dx,
        cy: CANVAS_CENTER_PX + 2.0 + dy,
        inv_sx: 1.0 / sx,
        inv_sy: 1.0 / sy,
        dist_scale: sx.min(sy),
        cos_tilt: tilt_rad.cos(),
        sin_tilt: tilt_rad.sin(),
        phase,
        badge_dx,
        badge_dy,
        z_alpha,
        luma_scale,
        is_blinking: pose == BuddyPose::Typing && frame == TYPING_BLINK_FRAME,
        orbit_cos: orbit_angle.cos(),
        orbit_sin: orbit_angle.sin(),
    }
}

/// Evaluates the signed distance field (in local companion pixels) for each of the 8 `StandardBuddy` shapes.
#[inline]
fn companion_body_sdf(buddy: StandardBuddy, x: f32, y: f32, phase: f32) -> f32 {
    match buddy {
        StandardBuddy::Squircle => sd_rounded_box(x, y, 17.0, 16.5, 7.5),
        StandardBuddy::Pill => sd_rounded_box(x, y, 13.0, 18.5, 12.5),
        StandardBuddy::Spark => {
            let pulse = 1.0 + 0.04 * phase.sin();
            sd_four_point_star(x / pulse, y / pulse, 21.0, 10.5) * pulse
        }
        StandardBuddy::Hex => sd_regular_hexagon(x, y, 16.5) - 2.6,
        StandardBuddy::Cloud => {
            let base = sd_rounded_box(x, y - 4.5, 17.0, 9.0, 8.5);
            let center_lobe = sd_circle(x, y + 3.5, 11.2);
            let left_lobe = sd_circle(x + 9.5, y - 0.5, 8.8);
            let right_lobe = sd_circle(x - 9.5, y - 0.5, 8.8);
            base.min(center_lobe).min(left_lobe).min(right_lobe)
        }
        StandardBuddy::Cube => sd_rounded_box(x, y, 16.5, 16.5, 4.2),
        StandardBuddy::Orbit => sd_circle(x, y, 15.2),
        StandardBuddy::Ghost => {
            let dome = sd_circle(x, y + 3.5, 15.0);
            let wave = (x * 0.42 + phase).sin() * 2.2;
            let skirt = sd_rounded_box(x, y - 4.0, 15.0, 11.5 + wave * 0.5, 2.5);
            dome.min(skirt)
        }
    }
}

/// Signed distance to a tilted elliptical orbital ring around `StandardBuddy::Orbit`.
#[inline]
fn sd_orbit_ring(x: f32, y: f32) -> f32 {
    let rx = x * 0.96 - y * 0.28;
    let ry = x * 0.28 + y * 0.96;
    sd_ellipse(rx, ry, 21.5, 7.6).abs() - 1.4
}

/// Composites expressive eyes and mouth matching `pose` onto the companion face.
#[allow(clippy::too_many_arguments)]
#[inline]
fn composite_face(
    pose: BuddyPose,
    is_blinking: bool,
    luma_scale: f32,
    x: f32,
    y: f32,
    body_mask: f32,
    out_r: &mut f32,
    out_g: &mut f32,
    out_b: &mut f32,
    out_a: &mut f32,
) {
    let ink_r = INK_COLOR[0] * luma_scale;
    let ink_g = INK_COLOR[1] * luma_scale;
    let ink_b = INK_COLOR[2] * luma_scale;

    match pose {
        BuddyPose::Typing => {
            if is_blinking {
                let blink_d = sd_segment(x.abs(), y, 3.2, -1.8, 7.8, -1.8) - 1.25;
                let cov = aa_coverage(blink_d) * body_mask;
                if cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, cov);
                }
            } else {
                let eye_d = sd_circle(x.abs() - 5.4, y + 2.0, 2.5);
                let eye_cov = aa_coverage(eye_d) * body_mask;
                if eye_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, eye_cov);
                }
                let glint_d = sd_circle(x.abs() - 4.7, y + 2.8, 0.85);
                let glint_cov = aa_coverage(glint_d) * body_mask;
                if glint_cov > 0.0 {
                    composite_over(
                        out_r,
                        out_g,
                        out_b,
                        out_a,
                        WHITE_COLOR[0],
                        WHITE_COLOR[1],
                        WHITE_COLOR[2],
                        glint_cov,
                    );
                }
            }
            let smile_d = sd_smile_arc(x, y - 2.8, 4.2, true);
            let smile_cov = aa_coverage(smile_d) * body_mask;
            if smile_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, smile_cov);
            }
        }
        BuddyPose::Waving => {
            let ex = x.abs() - 5.6;
            let ey = y + 2.2;
            let chevron_l = sd_segment(ex, ey, -2.5, 1.0, 0.0, -1.7);
            let chevron_r = sd_segment(ex, ey, 0.0, -1.7, 2.5, 1.0);
            let eye_cov = aa_coverage(chevron_l.min(chevron_r) - 1.2) * body_mask;
            if eye_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, eye_cov);
            }
            let mouth_d = sd_circle(x, y - 2.6, 3.6).max(2.2 - y);
            let mouth_cov = aa_coverage(mouth_d) * body_mask;
            if mouth_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, mouth_cov);
            }
        }
        BuddyPose::Snoozing => {
            let sleepy_d = sd_smile_arc(x.abs() - 5.5, y + 1.5, 2.6, true);
            let eye_cov = aa_coverage(sleepy_d) * body_mask;
            if eye_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, eye_cov);
            }
            let mouth_d = sd_circle(x, y - 4.0, 1.35);
            let mouth_cov = aa_coverage(mouth_d) * body_mask;
            if mouth_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, mouth_cov);
            }
        }
        BuddyPose::Alarmed => {
            let ex = x.abs() - 5.6;
            let ey = y + 2.2;
            let sclera_d = sd_circle(ex, ey, 3.5);
            let sclera_cov = aa_coverage(sclera_d) * body_mask;
            if sclera_cov > 0.0 {
                composite_over(
                    out_r,
                    out_g,
                    out_b,
                    out_a,
                    WHITE_COLOR[0],
                    WHITE_COLOR[1],
                    WHITE_COLOR[2],
                    sclera_cov,
                );
            }
            let ring_cov = aa_coverage(sclera_d.abs() - 0.75) * body_mask;
            if ring_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, ring_cov);
            }
            let pupil_cov = aa_coverage(sd_circle(ex, ey, 1.35)) * body_mask;
            if pupil_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, pupil_cov);
            }
            let mouth_d = sd_ellipse(x, y - 4.2, 2.5, 3.0);
            let mouth_cov = aa_coverage(mouth_d) * body_mask;
            if mouth_cov > 0.0 {
                composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, mouth_cov);
            }
        }
    }
}

/// Composites crisp pose status badges in the top-right quadrant (`!` amber, `z` drifting, `?` red).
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
            let by = fy - (12.0 + badge_dy);
            let stem = sd_segment(bx, by, 0.0, -7.2, 0.0, 1.8) - 2.1;
            let dot = sd_circle(bx, by - 6.6, 2.1);
            let d = stem.min(dot);
            composite_outlined_glyph(d, WAVING_AMBER_COLOR, 1.0, out_r, out_g, out_b, out_a);
        }
        BuddyPose::Snoozing => {
            let bx = fx - (50.0 + badge_dx);
            let by = fy - (15.5 + badge_dy);
            let top = sd_segment(bx, by, -4.2, -4.0, 4.2, -4.0);
            let diag = sd_segment(bx, by, 4.2, -4.0, -4.2, 4.0);
            let bot = sd_segment(bx, by, -4.2, 4.0, 4.2, 4.0);
            let d = top.min(diag).min(bot) - 1.35;
            composite_outlined_glyph(d, SNOOZING_Z_COLOR, z_alpha, out_r, out_g, out_b, out_a);
        }
        BuddyPose::Alarmed => {
            let bx = fx - (52.0 + badge_dx);
            let by = fy - (12.5 + badge_dy);
            let hook_top = sd_circle(bx, by + 3.2, 4.0).abs() - 1.85;
            let hook = if by < -3.2 || bx > 0.0 {
                hook_top
            } else {
                100.0
            };
            let stem = sd_segment(bx, by, 0.2, 0.8, 0.2, 3.0) - 1.85;
            let neck = sd_segment(bx, by, 3.6, -1.8, 0.2, 0.8) - 1.85;
            let dot = sd_circle(bx - 0.2, by - 7.0, 2.0);
            let d = hook.min(stem).min(neck).min(dot);
            composite_outlined_glyph(d, ALARMED_RED_COLOR, 1.0, out_r, out_g, out_b, out_a);
        }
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
    let outer_cov = aa_coverage(sdf - 1.35) * opacity;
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
    if new_a > 1e-6 {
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
    value.clamp(0.0, 255.0).round() as u8
}

/// Signed distance to a circle of radius `r` centered at the origin.
#[inline]
fn sd_circle(x: f32, y: f32, r: f32) -> f32 {
    (x * x + y * y).sqrt() - r
}

/// Approximate Euclidean signed distance to an axis-aligned ellipse `(rx, ry)`.
#[inline]
fn sd_ellipse(x: f32, y: f32, rx: f32, ry: f32) -> f32 {
    let nx = x / rx;
    let ny = y / ry;
    let len = (nx * nx + ny * ny).sqrt();
    (len - 1.0) * rx.min(ry)
}

/// Signed distance to a rounded box with half-extents `(bx, by)` and corner radius `r`.
#[inline]
fn sd_rounded_box(x: f32, y: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = x.abs() - (bx - r);
    let qy = y.abs() - (by - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Signed distance to a regular pointy-top hexagon with apothem `r`.
#[inline]
fn sd_regular_hexagon(x: f32, y: f32, r: f32) -> f32 {
    const KX: f32 = -0.866_025_4;
    const KY: f32 = 0.5;
    const KZ: f32 = 0.577_350_26;
    let mut px = x.abs();
    let mut py = y.abs();
    let dot = (KX * px + KY * py).min(0.0);
    px -= 2.0 * dot * KX;
    py -= 2.0 * dot * KY;
    px -= px.clamp(-KZ * r, KZ * r);
    py -= r;
    (px * px + py * py).sqrt() * py.signum()
}

/// Signed distance to a plump curved 4-point diamond star with outer reach `outer` and inner waist `waist`.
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
    signed - 2.6
}

/// Signed distance to a line segment from `(ax, ay)` to `(bx, by)`.
#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

/// Signed distance to a smooth smile (`downward_bowl == true`) or frown arc of half-width `radius`.
#[inline]
fn sd_smile_arc(x: f32, y: f32, radius: f32, downward_bowl: bool) -> f32 {
    let bowl_y = if downward_bowl { y } else { -y };
    if bowl_y >= 0.0 {
        (sd_circle(x, bowl_y, radius).abs() - 1.15).max(x.abs() - radius)
    } else {
        let end_x = x.abs() - radius;
        (end_x * end_x + bowl_y * bowl_y).sqrt() - 1.15
    }
}
