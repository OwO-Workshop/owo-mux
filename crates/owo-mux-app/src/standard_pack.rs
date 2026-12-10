use std::sync::OnceLock;

use owo_mux_core::{
    BUDDY_SPRITE_GRID_SIZE, BuddyPose, STANDARD_BUDDY_FRAME_COUNT, StandardBuddy, ThemeColors,
};

use crate::buddy_sprites::{RgbaSpriteBuffer, SpriteError, decode_rgba_png_with_limits};

/// Target Retina physical pixel edge length (`64x64`, oversampled 2.67x for crisp `24x24px` vector display).
pub const STANDARD_SPRITE_PIXEL_DIM: u32 = 64;
/// Exact width of the embedded `owo-buddies-sheet.png` master atlas (`8` frames x `64` px).
pub const OWO_SHEET_WIDTH: u32 = STANDARD_SPRITE_PIXEL_DIM * STANDARD_BUDDY_FRAME_COUNT as u32;
/// Exact height of the embedded `owo-buddies-sheet.png` master atlas (`16` chars x `4` poses x `64` px = `4096` px).
pub const OWO_SHEET_HEIGHT: u32 =
    STANDARD_SPRITE_PIXEL_DIM * (StandardBuddy::ALL.len() * BuddyPose::ALL.len()) as u32;
/// Edge length in pixels of one marker cell in `markers.png`.
pub const OWO_MARKER_CELL_DIM: u32 = 32;
/// Number of marker cells in `markers.png` (`attention`, `alarm`, `snooze`, `thinking`, `ok`, `star`).
pub const OWO_MARKER_COUNT: usize = 6;
/// Exact width of the embedded `markers.png` strip (`6` cells x `32` px).
pub const OWO_MARKERS_WIDTH: u32 = OWO_MARKER_CELL_DIM * OWO_MARKER_COUNT as u32;
/// Exact height of the embedded `markers.png` strip (`32` px).
pub const OWO_MARKERS_HEIGHT: u32 = OWO_MARKER_CELL_DIM;
/// Snoozing pose RGB dimming multiplier (~62% luminance on anodized body fill while eyes stay warm white).
pub const OWO_SNOOZING_LUMA_SCALE: f32 = 0.62;
/// Soft warm-white eye RGB (`#ECEAE4`) used during `BuddyPose::Snoozing` so eyes never turn black.
pub const OWO_WARM_WHITE_SOFT_RGB: [u8; 3] = [0xEC, 0xEA, 0xE4];
/// Number of bytes per RGBA/BGRA pixel.
const BYTES_PER_PIXEL: usize = 4;
/// Retina pixels per logical `16x16` silhouette cell (`64 / 16 = 4`).
const CELL_PIXELS: usize = STANDARD_SPRITE_PIXEL_DIM as usize / BUDDY_SPRITE_GRID_SIZE;
/// Outer corner rounding radius in `64x64` Retina pixels for `#4 Anodized Duo-Tone` vector silhouettes.
const VECTOR_CORNER_RADIUS_PX: f32 = 1.65;
/// Anti-aliasing half-band width in Retina pixels for crisp vector edge transitions.
const VECTOR_AA_HALF_PX: f32 = 0.5;
/// Peak top-specular white blend weight for `#4 Anodized Duo-Tone` matte + specular top shading.
const ANODIZED_TOP_SPECULAR_WEIGHT: f32 = 0.22;
/// Subtle top-rim specular boost along top-exposed silhouette edges.
const ANODIZED_TOP_RIM_BOOST: f32 = 0.10;
/// Subtle bottom matte grounding shade factor for anodized hardware depth.
const ANODIZED_BOTTOM_MATTE_SHADE: f32 = 0.08;

/// Embedded clean-room Apache-2.0 OwO Buddy master sprite atlas (`512x4096` transparent RGBA) from `.owo-spec/assets/owo-buddies/`.
const OWO_BUDDIES_SHEET_PNG: &[u8] =
    include_bytes!("../../../.owo-spec/assets/owo-buddies/owo-buddies-sheet.png");
/// Embedded clean-room Apache-2.0 OwO Buddy pose marker badge strip (`192x32` transparent RGBA) from `.owo-spec/assets/owo-buddies/`.
const OWO_BUDDIES_MARKERS_PNG: &[u8] =
    include_bytes!("../../../.owo-spec/assets/owo-buddies/markers.png");

/// Decoded built-in OwO Standard PNG sprite sheets cached once per process.
struct OwOBuddySheets {
    /// Decoded `owo-buddies-sheet.png` (`512x4096`, 16 chars x 4 poses x 8 frames @ `64x64`).
    sheet: RgbaSpriteBuffer,
    /// Decoded `markers.png` (`192x32`, 6 marker badges @ `32x32`).
    markers: RgbaSpriteBuffer,
}

static OWO_BUDDY_SHEETS: OnceLock<Result<OwOBuddySheets, SpriteError>> = OnceLock::new();

/// Lazily decodes, validates exact dimensions, and caches the embedded OwO Buddy sheets once per process.
fn load_owo_buddy_sheets() -> Result<&'static OwOBuddySheets, SpriteError> {
    OWO_BUDDY_SHEETS
        .get_or_init(|| {
            let sheet = decode_rgba_png_with_limits(
                OWO_BUDDIES_SHEET_PNG,
                OWO_SHEET_WIDTH,
                OWO_SHEET_HEIGHT,
            )?;
            validate_exact_sheet_dims(
                "owo-buddies-sheet.png",
                &sheet,
                OWO_SHEET_WIDTH,
                OWO_SHEET_HEIGHT,
            )?;

            let markers = decode_rgba_png_with_limits(
                OWO_BUDDIES_MARKERS_PNG,
                OWO_MARKERS_WIDTH,
                OWO_MARKERS_HEIGHT,
            )?;
            validate_exact_sheet_dims(
                "markers.png",
                &markers,
                OWO_MARKERS_WIDTH,
                OWO_MARKERS_HEIGHT,
            )?;

            Ok(OwOBuddySheets { sheet, markers })
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Verifies `sheet` matches exact expected dimensions `expected_width x expected_height`.
fn validate_exact_sheet_dims(
    name: &str,
    sheet: &RgbaSpriteBuffer,
    expected_width: u32,
    expected_height: u32,
) -> Result<(), SpriteError> {
    if sheet.width != expected_width || sheet.height != expected_height {
        return Err(SpriteError::PngDecode(format!(
            "{name} dimensions {}x{} do not match required {}x{}",
            sheet.width, sheet.height, expected_width, expected_height
        )));
    }
    Ok(())
}

/// Renders one `64x64` Retina `#4 Anodized Duo-Tone` RGBA frame for `(buddy, pose, frame_index)` using the default `OwO Brass` theme.
pub fn render_standard_buddy_rgba(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<RgbaSpriteBuffer, SpriteError> {
    render_standard_buddy_themed_rgba(buddy, pose, frame_index, &ThemeColors::default())
}

/// Renders one `64x64` Retina `#4 Anodized Duo-Tone` RGBA frame harmonized to `colors`.
pub fn render_standard_buddy_themed_rgba(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
    colors: &ThemeColors,
) -> Result<RgbaSpriteBuffer, SpriteError> {
    let rgba = render_anodized_vector_frame(buddy, pose, frame_index, colors, false)?;
    Ok(RgbaSpriteBuffer {
        width: STANDARD_SPRITE_PIXEL_DIM,
        height: STANDARD_SPRITE_PIXEL_DIM,
        rgba,
    })
}

/// Renders one `64x64` Retina `#4 Anodized Duo-Tone` BGRA8 frame (`16,384` bytes) using the default `OwO Brass` theme.
pub fn render_standard_buddy_bgra(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<Vec<u8>, SpriteError> {
    render_standard_buddy_themed_bgra(buddy, pose, frame_index, &ThemeColors::default())
}

/// Renders one `64x64` Retina `#4 Anodized Duo-Tone` BGRA8 frame (`16,384` bytes) harmonized to `colors`.
pub fn render_standard_buddy_themed_bgra(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
    colors: &ThemeColors,
) -> Result<Vec<u8>, SpriteError> {
    render_anodized_vector_frame(buddy, pose, frame_index, colors, true)
}

/// Classification of one logical `16x16` cell in a Buddy silhouette frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SilhouetteCell {
    /// Transparent background cell.
    Empty,
    /// Matte anodized primary body cell bound to the active theme semantic slot.
    Body,
    /// Warm-white eye, mouth, or pose-badge cell (`#FFFFFF` / `#ECEAE4`, never black).
    EyeOrBadge,
}

/// Scales an RGB byte triplet by `scale`, clamped to `0..=255`.
#[inline]
fn scale_rgb(rgb: [u8; 3], scale: f32) -> [u8; 3] {
    [
        (f32::from(rgb[0]) * scale).round().clamp(0.0, 255.0) as u8,
        (f32::from(rgb[1]) * scale).round().clamp(0.0, 255.0) as u8,
        (f32::from(rgb[2]) * scale).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Squared Euclidean RGB distance used to classify source sheet body vs. eye pixels.
#[inline]
fn rgb_dist_sq(a: [u8; 3], b: [u8; 3]) -> i32 {
    let dr = i32::from(a[0]) - i32::from(b[0]);
    let dg = i32::from(a[1]) - i32::from(b[1]);
    let db = i32::from(a[2]) - i32::from(b[2]);
    dr * dr + dg * dg + db * db
}

/// Hermite smoothstep mapping `x` across `[edge0, edge1]` into `[0.0, 1.0]`.
#[inline]
fn smoothstep_f32(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Evaluates anti-aliased vector corner coverage (`0.0..=1.0`) for a sub-cell sample `(lx, ly)` in `(0..4, 0..4)`.
#[inline]
fn vector_cell_corner_coverage(
    lx: f32,
    ly: f32,
    has_left: bool,
    has_right: bool,
    has_up: bool,
    has_down: bool,
    radius: f32,
) -> f32 {
    let cell_size = CELL_PIXELS as f32;
    let mut signed_dist = -radius;
    if !has_left && !has_up && lx < radius && ly < radius {
        let dx = radius - lx;
        let dy = radius - ly;
        signed_dist = signed_dist.max((dx * dx + dy * dy).sqrt() - radius);
    }
    if !has_right && !has_up && lx > cell_size - radius && ly < radius {
        let dx = lx - (cell_size - radius);
        let dy = radius - ly;
        signed_dist = signed_dist.max((dx * dx + dy * dy).sqrt() - radius);
    }
    if !has_left && !has_down && lx < radius && ly > cell_size - radius {
        let dx = radius - lx;
        let dy = ly - (cell_size - radius);
        signed_dist = signed_dist.max((dx * dx + dy * dy).sqrt() - radius);
    }
    if !has_right && !has_down && lx > cell_size - radius && ly > cell_size - radius {
        let dx = lx - (cell_size - radius);
        let dy = ly - (cell_size - radius);
        signed_dist = signed_dist.max((dx * dx + dy * dy).sqrt() - radius);
    }
    ((VECTOR_AA_HALF_PX - signed_dist) / (2.0 * VECTOR_AA_HALF_PX)).clamp(0.0, 1.0)
}

/// Renders one `64x64` Retina `#4 Anodized Duo-Tone` vector frame for `(buddy, pose, frame_index)` harmonized to `colors`.
fn render_anodized_vector_frame(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
    colors: &ThemeColors,
    swap_rb: bool,
) -> Result<Vec<u8>, SpriteError> {
    let sheets = load_owo_buddy_sheets()?;
    let dim = STANDARD_SPRITE_PIXEL_DIM as usize;
    let frame = frame_index % STANDARD_BUDDY_FRAME_COUNT;
    let src_x = frame * dim;
    let src_y = (buddy.index() * BuddyPose::ALL.len() + pose.index()) * dim;
    let sheet_w = sheets.sheet.width as usize;

    let expected_src_body = if pose == BuddyPose::Snoozing {
        scale_rgb(buddy.signature_rgb(), OWO_SNOOZING_LUMA_SCALE)
    } else {
        buddy.signature_rgb()
    };
    let expected_src_eye = if pose == BuddyPose::Snoozing {
        scale_rgb([255, 255, 255], OWO_SNOOZING_LUMA_SCALE)
    } else {
        [255, 255, 255]
    };

    let mut grid = [[SilhouetteCell::Empty; BUDDY_SPRITE_GRID_SIZE]; BUDDY_SPRITE_GRID_SIZE];
    let mut min_gy = BUDDY_SPRITE_GRID_SIZE;
    let mut max_gy = 0usize;

    for (gy, row) in grid.iter_mut().enumerate() {
        let sy = src_y + gy * CELL_PIXELS + CELL_PIXELS / 2;
        for (gx, cell) in row.iter_mut().enumerate() {
            let sx = src_x + gx * CELL_PIXELS + CELL_PIXELS / 2;
            let off = (sy * sheet_w + sx) * BYTES_PER_PIXEL;
            let px = sheets
                .sheet
                .rgba
                .get(off..off + BYTES_PER_PIXEL)
                .ok_or(SpriteError::ArithmeticOverflow)?;
            if px[3] == 0 {
                continue;
            }
            let sample = [px[0], px[1], px[2]];
            *cell = if rgb_dist_sq(sample, expected_src_eye) < rgb_dist_sq(sample, expected_src_body)
            {
                SilhouetteCell::EyeOrBadge
            } else {
                SilhouetteCell::Body
            };
            min_gy = min_gy.min(gy);
            max_gy = max_gy.max(gy);
        }
    }

    let theme_body = buddy.theme_body_rgb(colors);
    let body_base = if pose == BuddyPose::Snoozing {
        scale_rgb(theme_body, OWO_SNOOZING_LUMA_SCALE)
    } else {
        theme_body
    };
    let eye_rgb = if pose == BuddyPose::Snoozing {
        OWO_WARM_WHITE_SOFT_RGB
    } else {
        StandardBuddy::warm_white_eye_rgb()
    };

    let min_py = (min_gy * CELL_PIXELS) as f32;
    let max_py = ((max_gy + 1) * CELL_PIXELS) as f32;
    let span_py = (max_py - min_py).max(1.0);

    let specular_scale = if pose == BuddyPose::Snoozing {
        OWO_SNOOZING_LUMA_SCALE * 0.5
    } else {
        1.0
    };

    let mut out = vec![0u8; dim * dim * BYTES_PER_PIXEL];
    for py in 0..dim {
        let gy = py / CELL_PIXELS;
        let ly = (py % CELL_PIXELS) as f32 + 0.5;
        let vy = (((py as f32) + 0.5 - min_py) / span_py).clamp(0.0, 1.0);
        let top_sheen =
            (1.0 - smoothstep_f32(0.0, 0.42, vy)) * ANODIZED_TOP_SPECULAR_WEIGHT * specular_scale;
        let bottom_shade = smoothstep_f32(0.68, 1.0, vy) * ANODIZED_BOTTOM_MATTE_SHADE;

        for px in 0..dim {
            let gx = px / CELL_PIXELS;
            let cell = grid[gy][gx];
            if cell == SilhouetteCell::Empty {
                continue;
            }
            let lx = (px % CELL_PIXELS) as f32 + 0.5;
            let has_left = gx > 0 && grid[gy][gx - 1] != SilhouetteCell::Empty;
            let has_right =
                gx + 1 < BUDDY_SPRITE_GRID_SIZE && grid[gy][gx + 1] != SilhouetteCell::Empty;
            let has_up = gy > 0 && grid[gy - 1][gx] != SilhouetteCell::Empty;
            let has_down =
                gy + 1 < BUDDY_SPRITE_GRID_SIZE && grid[gy + 1][gx] != SilhouetteCell::Empty;

            let coverage = vector_cell_corner_coverage(
                lx,
                ly,
                has_left,
                has_right,
                has_up,
                has_down,
                VECTOR_CORNER_RADIUS_PX,
            );
            let alpha = (coverage * 255.0).round().clamp(0.0, 255.0) as u8;
            if alpha == 0 {
                continue;
            }

            let (r, g, b) = match cell {
                SilhouetteCell::EyeOrBadge => (eye_rgb[0], eye_rgb[1], eye_rgb[2]),
                SilhouetteCell::Body => {
                    let rim = if !has_up && ly <= 1.5 {
                        ANODIZED_TOP_RIM_BOOST * specular_scale
                    } else {
                        0.0
                    };
                    let spec = (top_sheen + rim).clamp(0.0, 0.36);
                    let shade = 1.0 - bottom_shade;
                    let apply = |ch: u8| -> u8 {
                        let base = f32::from(ch) * shade;
                        (base + (255.0 - base) * spec).round().clamp(0.0, 255.0) as u8
                    };
                    (apply(body_base[0]), apply(body_base[1]), apply(body_base[2]))
                }
                SilhouetteCell::Empty => continue,
            };

            let off = (py * dim + px) * BYTES_PER_PIXEL;
            if swap_rb {
                out[off] = b;
                out[off + 1] = g;
                out[off + 2] = r;
                out[off + 3] = alpha;
            } else {
                out[off] = r;
                out[off + 1] = g;
                out[off + 2] = b;
                out[off + 3] = alpha;
            }
        }
    }

    Ok(out)
}

/// Slices one `32x32` RGBA pose marker badge (`0..OWO_MARKER_COUNT`) from `markers.png`.
pub fn render_marker_rgba(marker_index: usize) -> Result<RgbaSpriteBuffer, SpriteError> {
    if marker_index >= OWO_MARKER_COUNT {
        return Err(SpriteError::InvalidDimensions {
            width: u32::try_from(marker_index).unwrap_or(u32::MAX),
            height: 0,
        });
    }
    let sheets = load_owo_buddy_sheets()?;
    let cell = OWO_MARKER_CELL_DIM as usize;
    let rgba = slice_rect(&sheets.markers, marker_index * cell, 0, cell, cell, false)?;
    Ok(RgbaSpriteBuffer {
        width: OWO_MARKER_CELL_DIM,
        height: OWO_MARKER_CELL_DIM,
        rgba,
    })
}

/// Copies a `width x height` sub-rectangle from `sheet`, optionally swizzling R↔B into BGRA8.
fn slice_rect(
    sheet: &RgbaSpriteBuffer,
    src_x: usize,
    src_y: usize,
    width: usize,
    height: usize,
    swap_rb: bool,
) -> Result<Vec<u8>, SpriteError> {
    let sheet_w = sheet.width as usize;
    let sheet_h = sheet.height as usize;
    let end_x = src_x
        .checked_add(width)
        .ok_or(SpriteError::ArithmeticOverflow)?;
    let end_y = src_y
        .checked_add(height)
        .ok_or(SpriteError::ArithmeticOverflow)?;
    if end_x > sheet_w || end_y > sheet_h {
        return Err(SpriteError::InvalidDimensions {
            width: u32::try_from(end_x).unwrap_or(u32::MAX),
            height: u32::try_from(end_y).unwrap_or(u32::MAX),
        });
    }

    let row_bytes = width
        .checked_mul(BYTES_PER_PIXEL)
        .ok_or(SpriteError::ArithmeticOverflow)?;
    let total_bytes = row_bytes
        .checked_mul(height)
        .ok_or(SpriteError::ArithmeticOverflow)?;
    let mut out = vec![0u8; total_bytes];

    for row in 0..height {
        let src_start = ((src_y + row) * sheet_w + src_x) * BYTES_PER_PIXEL;
        let dst_start = row * row_bytes;
        let src_slice = sheet
            .rgba
            .get(src_start..src_start + row_bytes)
            .ok_or(SpriteError::ArithmeticOverflow)?;
        let dst_slice = &mut out[dst_start..dst_start + row_bytes];
        if swap_rb {
            for (dst_px, src_px) in dst_slice
                .as_chunks_mut::<BYTES_PER_PIXEL>()
                .0
                .iter_mut()
                .zip(src_slice.as_chunks::<BYTES_PER_PIXEL>().0.iter())
            {
                *dst_px = [src_px[2], src_px[1], src_px[0], src_px[3]];
            }
        } else {
            dst_slice.copy_from_slice(src_slice);
        }
    }

    Ok(out)
}
