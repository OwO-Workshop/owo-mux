use std::sync::OnceLock;

use owo_mux_core::{BuddyPose, STANDARD_BUDDY_FRAME_COUNT, StandardBuddy};

use crate::buddy_sprites::{RgbaSpriteBuffer, SpriteError, decode_rgba_png_with_limits};

/// Target Retina physical pixel edge length (`64x64`, `16x16` logical @4x nearest-neighbor).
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
/// Snoozing pose RGB dimming multiplier (~62% luminance while preserving the strict 2-color rule).
pub const OWO_SNOOZING_LUMA_SCALE: f32 = 0.62;
/// Number of bytes per RGBA/BGRA pixel.
const BYTES_PER_PIXEL: usize = 4;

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

/// Slices one `64x64` Retina RGBA frame for `(buddy, pose, frame_index)` from `owo-buddies-sheet.png`.
pub fn render_standard_buddy_rgba(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<RgbaSpriteBuffer, SpriteError> {
    let rgba = slice_standard_buddy_frame(buddy, pose, frame_index, false)?;
    Ok(RgbaSpriteBuffer {
        width: STANDARD_SPRITE_PIXEL_DIM,
        height: STANDARD_SPRITE_PIXEL_DIM,
        rgba,
    })
}

/// Slices one `64x64` Retina BGRA8 frame (`16,384` bytes) for `(buddy, pose, frame_index)` directly from `owo-buddies-sheet.png`.
pub fn render_standard_buddy_bgra(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<Vec<u8>, SpriteError> {
    slice_standard_buddy_frame(buddy, pose, frame_index, true)
}

/// Shared atlas frame slicer for `render_standard_buddy_rgba` and `render_standard_buddy_bgra` (`RULE-027`).
fn slice_standard_buddy_frame(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
    swap_rb: bool,
) -> Result<Vec<u8>, SpriteError> {
    let sheets = load_owo_buddy_sheets()?;
    let dim = STANDARD_SPRITE_PIXEL_DIM as usize;
    let frame = frame_index % STANDARD_BUDDY_FRAME_COUNT;
    let src_x = frame * dim;
    let src_y = (buddy.index() * BuddyPose::ALL.len() + pose.index()) * dim;
    slice_rect(&sheets.sheet, src_x, src_y, dim, dim, swap_rb)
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
