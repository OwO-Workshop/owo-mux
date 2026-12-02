use std::f32::consts::{FRAC_PI_4, TAU};

use code_buddy_core::{BuddyPose, STANDARD_BUDDY_FRAME_COUNT, StandardBuddy};

/// Target Retina physical pixel edge length (64x64 BGRA8, 1:1 at 2x scale for 32x32 logical display).
pub const STANDARD_SPRITE_PIXEL_DIM: u32 = 64;
/// Number of BGRA channels per pixel.
const BGRA_BYTES_PER_PIXEL: usize = 4;
/// Canvas center coordinate in pixel space (`32.0` for 64x64).
pub(crate) const CANVAS_CENTER_PX: f32 = 32.0;
/// Anti-aliasing half-band width in pixels (`1.0` px smooth ramp across `[-0.5, +0.5]`).
const AA_HALF_WIDTH_PX: f32 = 0.5;
/// Crisp dark outline stroke thickness around companion bodies in pixels.
pub(crate) const OUTLINE_WIDTH_PX: f32 = 1.5;
/// Dark readability outline stroke thickness around top-right pose badges in pixels.
const GLYPH_OUTLINE_WIDTH_PX: f32 = 1.35;
/// Snoozing pose RGB dimming multiplier (~62% luminance so active Buddies pop).
pub(crate) const SNOOZING_LUMA_SCALE: f32 = 0.62;
/// Frame index in `BuddyPose::Typing` where the companion performs a natural eye blink.
const TYPING_BLINK_FRAME: usize = 6;
/// Number of animation frames per cycle as `f32`.
const FRAME_COUNT_F32: f32 = STANDARD_BUDDY_FRAME_COUNT as f32;
/// Maximum 8-bit color channel value as `f32` for alpha conversion and clamping.
pub(crate) const CHANNEL_MAX_F32: f32 = 255.0;
/// Small positive threshold avoiding division by zero in compositing and segment SDFs.
const EPSILON_F32: f32 = 1e-6;
/// Local-space bounding-box half-extent skipping empty pixels outside companion geometry.
const BODY_BBOX_HALF_EXTENT_PX: f32 = 25.5;
/// Major semi-axis of `StandardBuddy::Orbit`'s tilted orbital ring in local pixels.
const ORBIT_RING_RX: f32 = 21.5;
/// Minor semi-axis of `StandardBuddy::Orbit`'s tilted orbital ring in local pixels.
const ORBIT_RING_RY: f32 = 7.6;
/// Cosine of `StandardBuddy::Orbit`'s orbital ring tilt angle (~16.3 degrees).
const ORBIT_TILT_COS: f32 = 0.96;
/// Sine of `StandardBuddy::Orbit`'s orbital ring tilt angle (~16.3 degrees).
const ORBIT_TILT_SIN: f32 = 0.28;
/// Half-stroke thickness of `StandardBuddy::Orbit`'s orbital ring in pixels.
const ORBIT_RING_HALF_STROKE_PX: f32 = 1.4;
/// Radius of `StandardBuddy::Orbit`'s orbiting satellite dot in pixels.
const ORBIT_SATELLITE_RADIUS_PX: f32 = 2.7;
/// Minimum X pixel coordinate for evaluating top-right pose badges.
pub(crate) const BADGE_MIN_X_PX: f32 = 38.0;
/// Maximum Y pixel coordinate for evaluating top-right pose badges.
pub(crate) const BADGE_MAX_Y_PX: f32 = 30.0;
/// Signed-distance constants for regular hexagon folding (`-sqrt(3)/2`, `1/2`, `1/sqrt(3)`).
const HEX_FOLD_X: f32 = -0.866_025_4;
/// Y component of regular hexagon normal vector (`sin(30 deg)`).
const HEX_FOLD_Y: f32 = 0.5;
/// Tangent of 30 degrees (`tan(pi/6) = 1/sqrt(3)`) clamping regular hexagon edges.
pub(crate) const HEX_FOLD_TAN: f32 = 0.577_350_26;

/// Dark ink RGB (`#151828`) used for eyes, mouths, and body outlines.
pub(crate) const INK_COLOR: [f32; 3] = [21.0, 24.0, 40.0];
/// Soft white highlight / sclera RGB (`#F8FAFC`).
pub(crate) const WHITE_COLOR: [f32; 3] = [248.0, 250.0, 252.0];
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
    /// Precomputed `Spark` star scale pulse (`1.0 + 0.04 * sin(phase)`).
    spark_pulse: f32,
    /// Precomputed reciprocal of `spark_pulse`.
    spark_inv_pulse: f32,
    /// Pose-specific badge horizontal drift offset in pixels.
    badge_dx: f32,
    /// Pose-specific badge vertical bob or drift offset in pixels.
    badge_dy: f32,
    /// Opacity multiplier for drifting `Snoozing` `z` glyph.
    z_alpha: f32,
    /// RGB luminance multiplier (`1.0` normally, dimmed for `Snoozing`).
    luma_scale: f32,
    /// Whether `Typing` eyes are blinking on this frame.
    is_blinking: bool,
    /// Vertical face offset in local pixels per companion shape.
    face_y_offset: f32,
    /// Local-space X coordinate of `StandardBuddy::Orbit`'s orbiting satellite dot.
    sat_x: f32,
    /// Local-space Y coordinate of `StandardBuddy::Orbit`'s orbiting satellite dot.
    sat_y: f32,
    /// True when `StandardBuddy::Orbit`'s satellite is on the front half of its tilted ring.
    sat_in_front: bool,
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
    let has_badge = pose != BuddyPose::Typing;

    let ink_dim = scale_rgb(INK_COLOR, tf.luma_scale);
    let accent_dim = scale_rgb(palette.accent, tf.luma_scale);
    let white_dim = scale_rgb(WHITE_COLOR, tf.luma_scale);

    for py in 0..dim {
        let fy = py as f32 + 0.5;
        let row_base = py * dim * BGRA_BYTES_PER_PIXEL;
        let dy = fy - tf.cy;
        let in_badge_y = has_badge && fy <= BADGE_MAX_Y_PX;

        for px in 0..dim {
            let fx = px as f32 + 0.5;
            let dx = fx - tf.cx;
            let lx = (dx * tf.cos_tilt + dy * tf.sin_tilt) * tf.inv_sx;
            let ly = (-dx * tf.sin_tilt + dy * tf.cos_tilt) * tf.inv_sy;
            let in_body_box =
                lx.abs() <= BODY_BBOX_HALF_EXTENT_PX && ly.abs() <= BODY_BBOX_HALF_EXTENT_PX;
            let in_badge_box = in_badge_y && fx >= BADGE_MIN_X_PX;

            if !in_body_box && !in_badge_box {
                continue;
            }

            let mut out_r = 0.0f32;
            let mut out_g = 0.0f32;
            let mut out_b = 0.0f32;
            let mut out_a = 0.0f32;

            let orbit_sample = if has_orbit_ring && in_body_box {
                Some(sample_orbit_ring(lx, ly))
            } else {
                None
            };

            if let Some((ring_cov, ring_in_front)) = orbit_sample
                && ring_cov > 0.0
                && !ring_in_front
            {
                composite_over(
                    &mut out_r,
                    &mut out_g,
                    &mut out_b,
                    &mut out_a,
                    accent_dim[0],
                    accent_dim[1],
                    accent_dim[2],
                    ring_cov * 0.85,
                );
            }
            if has_orbit_ring && in_body_box && !tf.sat_in_front {
                composite_orbit_satellite(
                    lx, ly, tf.sat_x, tf.sat_y, white_dim, &mut out_r, &mut out_g, &mut out_b,
                    &mut out_a,
                );
            }

            if in_body_box {
                let body_sdf = companion_body_sdf(buddy, lx, ly, tf) * tf.dist_scale;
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

                    if fill_cov > 0.0 {
                        if (-13.0..=4.0).contains(&lx) && (-15.0..=-6.0).contains(&ly) {
                            let spec_d = sd_ellipse_euclid(lx + 4.5, ly + 10.5, 7.5, 3.2);
                            let spec_cov = aa_coverage(spec_d) * 0.24 * fill_cov;
                            if spec_cov > 0.0 {
                                r = lerp(r, WHITE_COLOR[0], spec_cov);
                                g = lerp(g, WHITE_COLOR[1], spec_cov);
                                b = lerp(b, WHITE_COLOR[2], spec_cov);
                            }
                        }

                        if show_cheeks && (lx.abs() - 8.5).abs() <= 3.5 && (ly - 2.6).abs() <= 3.5 {
                            let cheek_d = sd_circle(lx.abs() - 8.5, ly - 2.6, 2.7);
                            let cheek_cov = aa_coverage(cheek_d) * 0.38 * fill_cov;
                            if cheek_cov > 0.0 {
                                r = lerp(r, palette.cheek[0], cheek_cov);
                                g = lerp(g, palette.cheek[1], cheek_cov);
                                b = lerp(b, palette.cheek[2], cheek_cov);
                            }
                        }
                    }

                    r *= tf.luma_scale;
                    g *= tf.luma_scale;
                    b *= tf.luma_scale;

                    let body_r = lerp(ink_dim[0], r, fill_cov);
                    let body_g = lerp(ink_dim[1], g, fill_cov);
                    let body_b = lerp(ink_dim[2], b, fill_cov);

                    composite_over(
                        &mut out_r, &mut out_g, &mut out_b, &mut out_a, body_r, body_g, body_b,
                        outer_cov,
                    );

                    if fill_cov > 0.05 {
                        let fly = ly - tf.face_y_offset;
                        if lx.abs() <= 11.5 && (-8.5..=9.5).contains(&fly) {
                            composite_face(
                                pose,
                                tf.is_blinking,
                                ink_dim,
                                lx,
                                fly,
                                fill_cov,
                                &mut out_r,
                                &mut out_g,
                                &mut out_b,
                                &mut out_a,
                            );
                        }
                    }
                }
            }

            if let Some((ring_cov, ring_in_front)) = orbit_sample
                && ring_cov > 0.0
                && ring_in_front
            {
                composite_over(
                    &mut out_r,
                    &mut out_g,
                    &mut out_b,
                    &mut out_a,
                    accent_dim[0],
                    accent_dim[1],
                    accent_dim[2],
                    ring_cov * 0.92,
                );
            }
            if has_orbit_ring && in_body_box && tf.sat_in_front {
                composite_orbit_satellite(
                    lx, ly, tf.sat_x, tf.sat_y, white_dim, &mut out_r, &mut out_g, &mut out_b,
                    &mut out_a,
                );
            }

            if in_badge_box {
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
                bgra[off + 3] = to_u8_channel(out_a * CHANNEL_MAX_F32);
            }
        }
    }

    bgra
}

/// Scales an RGB triplet uniformly by `scale`.
#[inline]
const fn scale_rgb(rgb: [f32; 3], scale: f32) -> [f32; 3] {
    [rgb[0] * scale, rgb[1] * scale, rgb[2] * scale]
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

/// Precomputes pose transform, squash/stretch, tilt, blink state, satellite position, and badge drift for `frame`.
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
            let mark_bob = if frame.is_multiple_of(2) { 0.0 } else { -1.4 };
            (0.0, hop_dy, sx, sy, tilt, 1.0, 0.0, mark_bob, 0.0)
        }
        BuddyPose::Snoozing => {
            let sway_y = 2.0 + sin_p * 1.1;
            let drift_progress = frame as f32 / FRAME_COUNT_F32;
            let z_dx = drift_progress * 4.2;
            let z_dy = -drift_progress * 4.8;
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
            let mark_bob = if frame.is_multiple_of(2) { -1.0 } else { 0.8 };
            (
                shake_dx, shake_dy, 0.98, 1.02, tilt, 1.0, 0.0, mark_bob, 0.0,
            )
        }
    };

    let orbit_angle = phase + FRAC_PI_4;
    let orbit_cos = orbit_angle.cos();
    let orbit_sin = orbit_angle.sin();
    let u = orbit_cos * ORBIT_RING_RX;
    let v = orbit_sin * ORBIT_RING_RY;
    let sat_x = u * ORBIT_TILT_COS + v * ORBIT_TILT_SIN;
    let sat_y = -u * ORBIT_TILT_SIN + v * ORBIT_TILT_COS;
    let spark_pulse = 1.0 + 0.04 * sin_p;

    let face_y_offset = match buddy {
        StandardBuddy::Cloud => 2.0,
        StandardBuddy::Ghost => -1.5,
        _ => 0.0,
    };

    FrameTransform {
        cx: CANVAS_CENTER_PX + dx,
        cy: CANVAS_CENTER_PX + 2.0 + dy,
        inv_sx: 1.0 / sx,
        inv_sy: 1.0 / sy,
        dist_scale: sx.min(sy),
        cos_tilt: tilt_rad.cos(),
        sin_tilt: tilt_rad.sin(),
        phase,
        spark_pulse,
        spark_inv_pulse: 1.0 / spark_pulse,
        badge_dx,
        badge_dy,
        z_alpha,
        luma_scale,
        is_blinking: pose == BuddyPose::Typing && frame == TYPING_BLINK_FRAME,
        face_y_offset,
        sat_x,
        sat_y,
        sat_in_front: orbit_sin >= 0.0,
    }
}

/// Evaluates the signed distance field (in local companion pixels) for each of the 8 `StandardBuddy` shapes.
#[inline]
fn companion_body_sdf(buddy: StandardBuddy, x: f32, y: f32, tf: FrameTransform) -> f32 {
    match buddy {
        StandardBuddy::Squircle => sd_rounded_box(x, y, 17.0, 16.5, 7.5),
        StandardBuddy::Pill => sd_rounded_box(x, y, 13.0, 18.5, 12.5),
        StandardBuddy::Spark => {
            sd_four_point_star(x * tf.spark_inv_pulse, y * tf.spark_inv_pulse, 21.0, 7.4)
                * tf.spark_pulse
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
            if y < -2.0 {
                dome
            } else {
                let wave = (x * 0.42 + tf.phase).sin() * 2.0;
                let skirt_half_h = 8.5 + wave * 0.5;
                let skirt_center_y = 6.0 + wave * 0.5;
                let skirt = sd_rounded_box(x, y - skirt_center_y, 15.0, skirt_half_h, 2.2);
                dome.min(skirt)
            }
        }
    }
}

/// Evaluates `StandardBuddy::Orbit`'s tilted orbital ring coverage and front/back occlusion side once per pixel.
#[inline]
fn sample_orbit_ring(x: f32, y: f32) -> (f32, bool) {
    let rx = x * ORBIT_TILT_COS - y * ORBIT_TILT_SIN;
    let ry = x * ORBIT_TILT_SIN + y * ORBIT_TILT_COS;
    if rx.abs() > ORBIT_RING_RX + 3.0 || ry.abs() > ORBIT_RING_RY + 3.0 {
        return (0.0, ry >= 0.0);
    }
    let ring_d =
        sd_ellipse_euclid(rx, ry, ORBIT_RING_RX, ORBIT_RING_RY).abs() - ORBIT_RING_HALF_STROKE_PX;
    (aa_coverage(ring_d), ry >= 0.0)
}

/// Composites `StandardBuddy::Orbit`'s satellite dot when `(lx, ly)` lies inside its local bounding box.
#[allow(clippy::too_many_arguments)]
#[inline]
fn composite_orbit_satellite(
    lx: f32,
    ly: f32,
    sat_x: f32,
    sat_y: f32,
    white_dim: [f32; 3],
    out_r: &mut f32,
    out_g: &mut f32,
    out_b: &mut f32,
    out_a: &mut f32,
) {
    let dx = lx - sat_x;
    let dy = ly - sat_y;
    let bound = ORBIT_SATELLITE_RADIUS_PX + 1.0;
    if dx.abs() > bound || dy.abs() > bound {
        return;
    }
    let sat_cov = aa_coverage(sd_circle(dx, dy, ORBIT_SATELLITE_RADIUS_PX));
    if sat_cov > 0.0 {
        composite_over(
            out_r,
            out_g,
            out_b,
            out_a,
            white_dim[0],
            white_dim[1],
            white_dim[2],
            sat_cov,
        );
    }
}

/// Composites expressive eyes and mouth matching `pose` onto the companion face.
#[allow(clippy::too_many_arguments)]
#[inline]
fn composite_face(
    pose: BuddyPose,
    is_blinking: bool,
    ink_dim: [f32; 3],
    x: f32,
    y: f32,
    body_mask: f32,
    out_r: &mut f32,
    out_g: &mut f32,
    out_b: &mut f32,
    out_a: &mut f32,
) {
    let ink_r = ink_dim[0];
    let ink_g = ink_dim[1];
    let ink_b = ink_dim[2];

    match pose {
        BuddyPose::Typing => {
            if y <= 1.5 {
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
                }
            }
            if y >= 0.5 && x.abs() <= 6.5 {
                let smile_d = sd_smile_arc(x, y - 2.8, 4.2);
                let smile_cov = aa_coverage(smile_d) * body_mask;
                if smile_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, smile_cov);
                }
            }
        }
        BuddyPose::Waving => {
            if y <= 1.0 {
                let ex = x.abs() - 5.6;
                let ey = y + 2.2;
                let chevron_l = sd_segment(ex, ey, -2.5, 1.0, 0.0, -1.7);
                let chevron_r = sd_segment(ex, ey, 0.0, -1.7, 2.5, 1.0);
                let eye_cov = aa_coverage(chevron_l.min(chevron_r) - 1.2) * body_mask;
                if eye_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, eye_cov);
                }
            }
            if y >= 1.0 && x.abs() <= 5.0 {
                let mouth_d = sd_circle(x, y - 2.6, 3.6).max(2.2 - y);
                let mouth_cov = aa_coverage(mouth_d) * body_mask;
                if mouth_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, mouth_cov);
                }
            }
        }
        BuddyPose::Snoozing => {
            if y <= 2.5 {
                let sleepy_d = sd_smile_arc(x.abs() - 5.5, y + 1.5, 2.6);
                let eye_cov = aa_coverage(sleepy_d) * body_mask;
                if eye_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, eye_cov);
                }
            }
            if y >= 2.0 && x.abs() <= 2.5 {
                let mouth_d = sd_circle(x, y - 4.0, 1.35);
                let mouth_cov = aa_coverage(mouth_d) * body_mask;
                if mouth_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, mouth_cov);
                }
            }
        }
        BuddyPose::Alarmed => {
            if y <= 2.5 {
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
                let pupil_cov = aa_coverage(sclera_d + 2.15) * body_mask;
                if pupil_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, pupil_cov);
                }
            }
            if y >= 0.5 && x.abs() <= 4.0 {
                let mouth_d = sd_ellipse_euclid(x, y - 4.2, 2.5, 3.0);
                let mouth_cov = aa_coverage(mouth_d) * body_mask;
                if mouth_cov > 0.0 {
                    composite_over(out_r, out_g, out_b, out_a, ink_r, ink_g, ink_b, mouth_cov);
                }
            }
        }
    }
}

/// Composites crisp pose status badges in the top-right quadrant (`!` amber, `z` drifting, `?` red).
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn composite_pose_badge(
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
pub(crate) fn aa_coverage(sdf: f32) -> f32 {
    (AA_HALF_WIDTH_PX - sdf).clamp(0.0, 1.0)
}

/// Straight-alpha Porter-Duff `source-over` compositing onto an accumulated pixel.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn composite_over(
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
pub(crate) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Clamps and rounds a floating-point channel `[0.0, 255.0]` to `u8`.
#[inline]
pub(crate) fn to_u8_channel(value: f32) -> u8 {
    value.clamp(0.0, CHANNEL_MAX_F32).round() as u8
}

/// Signed distance to a circle of radius `r` centered at the origin.
#[inline]
pub(crate) fn sd_circle(x: f32, y: f32, r: f32) -> f32 {
    (x * x + y * y).sqrt() - r
}

/// Gradient-normalized Euclidean signed distance to an axis-aligned ellipse `(rx, ry)` keeping stroke widths uniform.
#[inline]
fn sd_ellipse_euclid(x: f32, y: f32, rx: f32, ry: f32) -> f32 {
    let k0x = x / rx;
    let k0y = y / ry;
    let k0 = (k0x * k0x + k0y * k0y).sqrt();
    if k0 <= EPSILON_F32 {
        return -rx.min(ry);
    }
    let k1x = k0x / rx;
    let k1y = k0y / ry;
    let k1 = (k1x * k1x + k1y * k1y).sqrt();
    k0 * (k0 - 1.0) / k1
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

/// Signed distance to a regular flat-top hexagon with apothem `r`.
#[inline]
pub(crate) fn sd_regular_hexagon(x: f32, y: f32, r: f32) -> f32 {
    let mut px = x.abs();
    let mut py = y.abs();
    let dot = (HEX_FOLD_X * px + HEX_FOLD_Y * py).min(0.0);
    px -= 2.0 * dot * HEX_FOLD_X;
    py -= 2.0 * dot * HEX_FOLD_Y;
    px -= px.clamp(-HEX_FOLD_TAN * r, HEX_FOLD_TAN * r);
    py -= r;
    (px * px + py * py).sqrt() * py.signum()
}

/// Signed distance to a plump concave 4-point star with outer reach `outer` and inner waist `waist` (`waist < outer / 2`).
#[inline]
pub(crate) fn sd_four_point_star(x: f32, y: f32, outer: f32, waist: f32) -> f32 {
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
pub(crate) fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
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

/// Continuous signed distance to a smooth downward-curved smile arc (`y >= 0`) with round endcaps.
#[inline]
fn sd_smile_arc(x: f32, y: f32, radius: f32) -> f32 {
    if y >= 0.0 {
        sd_circle(x, y, radius).abs() - 1.15
    } else {
        let end_x = x.abs() - radius;
        (end_x * end_x + y * y).sqrt() - 1.15
    }
}
