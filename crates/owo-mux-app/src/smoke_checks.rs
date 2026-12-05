//! Pure CLI parsing, PNG pixel-invariant checks, atomic writes, and manifest serialization for `owo-mux-smoke` (`PROG-045`).
//!
//! Compiled strictly under `#[cfg(any(test, feature = "sim-harness"))]` so default release builds
//! never include visual test runner code.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{CoreError, JsonValue, RightDrawerTab};

use crate::panels::{STATUS_BAR_HEIGHT_PX, compute_artifact_preview_layout};
use crate::theme::{
    AMBIENT_SLIVER_HEIGHT_PX, COMMAND_PALETTE_MAX_HEIGHT_PX, COMMAND_PALETTE_MAX_WIDTH_PX,
    COMMAND_PALETTE_TOP_OFFSET_PX, PANEL_HEADER_HEIGHT_PX, RIGHT_DRAWER_DIVIDER_WIDTH_PX,
    SIDEBAR_WIDTH_PX, clamp_right_drawer_width_px, default_right_drawer_width_px,
};

/// Default logical viewport width in pixels for `owo-mux-smoke` captures (`PROG-051`).
pub const DEFAULT_SMOKE_WIDTH_PX: u32 = 1440;
/// Default logical viewport height in pixels for `owo-mux-smoke` captures (`PROG-051`).
pub const DEFAULT_SMOKE_HEIGHT_PX: u32 = 900;
/// Minimum allowed logical viewport width in pixels validated upfront by CLI parsing (`PROG-051`, `PROG-064`).
pub const MIN_SMOKE_WIDTH_PX: u32 = 640;
/// Maximum allowed logical viewport width in pixels validated upfront by CLI parsing (`PROG-051`, `PROG-064`).
pub const MAX_SMOKE_WIDTH_PX: u32 = 7680;
/// Minimum allowed logical viewport height in pixels validated upfront by CLI parsing (`PROG-051`, `PROG-064`).
pub const MIN_SMOKE_HEIGHT_PX: u32 = 480;
/// Maximum allowed logical viewport height in pixels validated upfront by CLI parsing (`PROG-051`, `PROG-064`).
pub const MAX_SMOKE_HEIGHT_PX: u32 = 4320;
/// Maximum supported HiDPI backing scale factor (`1x` through `4x`) (`PROG-051`).
const MAX_BACKING_SCALE: u32 = 4;
/// Bytes per RGBA8 pixel (`PROG-051`).
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Minimum distinct 24-bit RGB colors required in the center top `56 px` Ambient bar strip (`PROG-051`).
pub const MIN_AMBIENT_DISTINCT_COLORS: usize = 16;
/// Minimum distinct 24-bit RGB colors required inside the bottom-pinned Artifact hover preview screenshot (`PROG-051`).
pub const MIN_ARTIFACT_PREVIEW_DISTINCT_COLORS: usize = 16;
/// Minimum distinct 24-bit RGB colors required in each major panel crop (Sidebar, Terminal, Right Drawer) (`PROG-051`).
pub const MIN_PANEL_DISTINCT_COLORS: usize = 8;
/// Minimum distinct 24-bit RGB colors required across an offscreen `SettingsWindow` capture (`PROG-051`).
pub const MIN_SETTINGS_WINDOW_DISTINCT_COLORS: usize = 24;
/// Logical height in pixels of the top tab bar and pinned mini terminal preview band inside `SettingsWindow` (`PROG-051`).
const SETTINGS_WINDOW_HEADER_BAND_HEIGHT_PX: u32 = 200;
/// Per-channel delta threshold (`0..=255`) above which two pixels count as meaningfully changed (`PROG-051`).
const PIXEL_DIFF_CHANNEL_THRESHOLD: u8 = 4;
/// Minimum changed-pixel ratio required between distinct layout panels (`PROG-051`).
const MIN_PANEL_CONTRAST_DIFF_RATIO: f64 = 0.02;
/// Minimum changed-pixel ratio required for left/right major panel collapse transitions (`PROG-051`).
const MIN_LAYOUT_TRANSITION_DIFF_RATIO: f64 = 0.05;
/// Minimum changed-pixel ratio required when switching Right Drawer tabs (`Tickets` -> `Artifacts`) (`PROG-051`).
const MIN_TAB_SWITCH_DIFF_RATIO: f64 = 0.02;
/// Minimum changed-pixel ratio required inside the bottom Artifact hover preview region vs `04-artifacts-tab` (`PROG-051`).
const MIN_ARTIFACT_PREVIEW_DIFF_RATIO: f64 = 0.05;
/// Minimum changed-pixel ratio required inside `regions.terminal` after applying a styled `TerminalSettingsUpdate` (`PROG-051`).
const MIN_TERMINAL_STYLING_DIFF_RATIO: f64 = 0.05;
/// Logical padding in pixels around the bottom Artifact hover preview viewport (`px_2` / `pb_2` = `8 px`) (`PROG-051`).
const ARTIFACT_PREVIEW_CONTAINER_PADDING_PX: u32 = 8;
/// Logical inset in pixels trimmed inside the Artifact hover preview card to exclude 1 px card borders (`PROG-051`).
const ARTIFACT_PREVIEW_BORDER_INSET_PX: u32 = 2;
/// Minimum changed-pixel ratio required inside full-window modal overlays (`05`–`09`) (`PROG-051`).
const MIN_MODAL_OVERLAY_DIFF_RATIO: f64 = 0.05;
/// Minimum changed-pixel ratio required inside compact anchored popovers (`10` Buddy Picker, `11` Ambient Popover) (`PROG-051`).
const MIN_POPOVER_OVERLAY_DIFF_RATIO: f64 = 0.02;
/// Logical inset in pixels trimmed from the top-center Ambient bar edges to exclude 1 px panel hairlines (`PROG-051`).
const AMBIENT_CROP_INSET_PX: u32 = 2;
/// Logical bottom margin in pixels reserved below the center terminal crop for the bottom Status Bar (`PROG-051`).
const TERMINAL_BOTTOM_STATUS_MARGIN_PX: u32 = 40;
/// Logical height in pixels inspected below the Ambient bar for the Ambient Style Picker popover (`PROG-051`).
const AMBIENT_POPOVER_REGION_HEIGHT_PX: u32 = 360;
/// Logical width in pixels inspected to the right of the Sidebar for the Buddy Character Picker popover (`PROG-051`).
const BUDDY_PICKER_REGION_WIDTH_PX: u32 = 520;
/// Logical top/bottom inset in pixels for the Buddy Character Picker inspection region (`PROG-051`).
const BUDDY_PICKER_VERTICAL_INSET_PX: u32 = 40;
/// ITU-R BT.601 luminance red coefficient (`PROG-051`).
const LUMA_RED_WEIGHT: f64 = 0.299;
/// ITU-R BT.601 luminance green coefficient (`PROG-051`).
const LUMA_GREEN_WEIGHT: f64 = 0.587;
/// ITU-R BT.601 luminance blue coefficient (`PROG-051`).
const LUMA_BLUE_WEIGHT: f64 = 0.114;
/// Process-wide sequence number keeping sibling atomic temp files unique.
static NEXT_ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Validated CLI configuration for a single `owo-mux-smoke` run (`PROG-064`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeCliConfig {
    /// Output directory receiving captured PNG screenshots and `manifest.json`.
    pub out_dir: PathBuf,
    /// Logical GPUI window width in points (`MIN_SMOKE_WIDTH_PX..=MAX_SMOKE_WIDTH_PX`).
    pub width: u32,
    /// Logical GPUI window height in points (`MIN_SMOKE_HEIGHT_PX..=MAX_SMOKE_HEIGHT_PX`).
    pub height: u32,
}

/// Top-level parsed CLI command for `owo-mux-smoke`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmokeCliAction {
    /// Execute headless screenshot capture and pixel-invariant verification.
    Run(SmokeCliConfig),
    /// Print CLI usage help and exit with status `0`.
    Help,
}

/// Returns the user-facing CLI usage string for `owo-mux-smoke`.
pub fn smoke_cli_usage_text() -> String {
    format!(
        "Usage: owo-mux-smoke --out-dir <dir> [--width {DEFAULT_SMOKE_WIDTH_PX}] [--height {DEFAULT_SMOKE_HEIGHT_PX}]\n\
         \n\
         Options:\n\
         \x20 --out-dir <dir>   Required output directory for PNGs and manifest.json\n\
         \x20 --width <px>      Logical window width ({MIN_SMOKE_WIDTH_PX}..={MAX_SMOKE_WIDTH_PX}, default {DEFAULT_SMOKE_WIDTH_PX})\n\
         \x20 --height <px>     Logical window height ({MIN_SMOKE_HEIGHT_PX}..={MAX_SMOKE_HEIGHT_PX}, default {DEFAULT_SMOKE_HEIGHT_PX})\n\
         \x20 -h, --help        Show this help message"
    )
}

/// Parses and validates `owo-mux-smoke` command-line arguments upfront without side effects (`PROG-064`).
pub fn parse_smoke_cli_args<I, S>(args: I) -> Result<SmokeCliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let raw: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string())
        .collect();
    let mut out_dir: Option<PathBuf> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;

    let mut index = 1usize;
    while index < raw.len() {
        let token = raw[index].as_str();
        if token == "-h" || token == "--help" {
            return Ok(SmokeCliAction::Help);
        }
        if let Some(value) = token.strip_prefix("--out-dir=") {
            assign_out_dir(&mut out_dir, value)?;
            index += 1;
            continue;
        }
        if token == "--out-dir" {
            let value = raw
                .get(index + 1)
                .ok_or_else(|| "missing value for `--out-dir`".to_string())?;
            assign_out_dir(&mut out_dir, value)?;
            index += 2;
            continue;
        }
        if let Some(value) = token.strip_prefix("--width=") {
            assign_dimension(
                &mut width,
                "--width",
                value,
                MIN_SMOKE_WIDTH_PX,
                MAX_SMOKE_WIDTH_PX,
            )?;
            index += 1;
            continue;
        }
        if token == "--width" {
            let value = raw
                .get(index + 1)
                .ok_or_else(|| "missing value for `--width`".to_string())?;
            assign_dimension(
                &mut width,
                "--width",
                value,
                MIN_SMOKE_WIDTH_PX,
                MAX_SMOKE_WIDTH_PX,
            )?;
            index += 2;
            continue;
        }
        if let Some(value) = token.strip_prefix("--height=") {
            assign_dimension(
                &mut height,
                "--height",
                value,
                MIN_SMOKE_HEIGHT_PX,
                MAX_SMOKE_HEIGHT_PX,
            )?;
            index += 1;
            continue;
        }
        if token == "--height" {
            let value = raw
                .get(index + 1)
                .ok_or_else(|| "missing value for `--height`".to_string())?;
            assign_dimension(
                &mut height,
                "--height",
                value,
                MIN_SMOKE_HEIGHT_PX,
                MAX_SMOKE_HEIGHT_PX,
            )?;
            index += 2;
            continue;
        }
        return Err(format!("unrecognized argument `{token}`"));
    }

    let out_dir = out_dir.ok_or_else(|| "missing required `--out-dir <dir>` flag".to_string())?;
    Ok(SmokeCliAction::Run(SmokeCliConfig {
        out_dir,
        width: width.unwrap_or(DEFAULT_SMOKE_WIDTH_PX),
        height: height.unwrap_or(DEFAULT_SMOKE_HEIGHT_PX),
    }))
}

/// Validates and stores `--out-dir`, rejecting empty strings and duplicate flags (`PROG-064`).
fn assign_out_dir(slot: &mut Option<PathBuf>, value: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err("duplicate `--out-dir` flag".into());
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("`--out-dir` must not be empty".into());
    }
    *slot = Some(PathBuf::from(trimmed));
    Ok(())
}

/// Parses and range-checks a logical pixel dimension flag (`--width` or `--height`) (`PROG-064`).
fn assign_dimension(
    slot: &mut Option<u32>,
    flag: &str,
    raw_value: &str,
    min: u32,
    max: u32,
) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("duplicate `{flag}` flag"));
    }
    let parsed: u32 = raw_value.trim().parse().map_err(|_| {
        format!("invalid `{flag}` value `{raw_value}` (expected integer {min}..={max})")
    })?;
    if parsed < min || parsed > max {
        return Err(format!(
            "`{flag}` value {parsed} out of range (expected {min}..={max})"
        ));
    }
    *slot = Some(parsed);
    Ok(())
}

/// Decoded tightly packed RGBA8 image pixels produced by `decode_rgba_png`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedRgbaImage {
    /// Physical image width in pixels.
    pub width: u32,
    /// Physical image height in pixels.
    pub height: u32,
    /// Tightly packed row-major RGBA8 pixel bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// Physical pixel-coordinate rectangle inside a `DecodedRgbaImage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    /// Left pixel coordinate (inclusive).
    pub x: u32,
    /// Top pixel coordinate (inclusive).
    pub y: u32,
    /// Rectangle width in physical pixels.
    pub width: u32,
    /// Rectangle height in physical pixels.
    pub height: u32,
}

impl PixelRect {
    /// Creates a physical-pixel rectangle from logical coordinates scaled by `backing_scale` and clamped to image bounds.
    pub fn from_logical_clamped(
        logical_x: u32,
        logical_y: u32,
        logical_width: u32,
        logical_height: u32,
        backing_scale: u32,
        image_width: u32,
        image_height: u32,
    ) -> Result<Self, CoreError> {
        let scale = backing_scale.max(1);
        let x0 = logical_x.saturating_mul(scale).min(image_width);
        let y0 = logical_y.saturating_mul(scale).min(image_height);
        let x1 = logical_x
            .saturating_add(logical_width)
            .saturating_mul(scale)
            .min(image_width);
        let y1 = logical_y
            .saturating_add(logical_height)
            .saturating_mul(scale)
            .min(image_height);
        let width = x1.saturating_sub(x0);
        let height = y1.saturating_sub(y0);
        if width == 0 || height == 0 {
            return Err(CoreError::backend(
                "smoke_checks",
                format!(
                    "empty physical crop rect from logical ({logical_x},{logical_y},{logical_width}x{logical_height}) at scale {scale} in {image_width}x{image_height}"
                ),
            ));
        }
        Ok(Self {
            x: x0,
            y: y0,
            width,
            height,
        })
    }
}

/// Color diversity and luminance spread statistics for one cropped image region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionStats {
    /// Number of pixels sampled inside the region.
    pub pixel_count: usize,
    /// Count of distinct 24-bit RGB colors observed inside the region.
    pub distinct_rgb_colors: usize,
    /// Population variance of BT.601 luminance (`0.0..=255.0`) across the region.
    pub luminance_variance: f64,
}

/// Pixel-level comparison metrics between two identically sized images within a `PixelRect`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionDiff {
    /// Number of pixels compared inside the region.
    pub pixel_count: usize,
    /// Number of pixels whose max RGB channel delta met or exceeded `PIXEL_DIFF_CHANNEL_THRESHOLD`.
    pub changed_pixels: usize,
    /// Fraction of compared pixels that changed (`0.0..=1.0`).
    pub changed_ratio: f64,
    /// Mean absolute per-channel RGB difference across all compared pixels (`0.0..=255.0`).
    pub mean_abs_channel_diff: f64,
}

/// Single automated pixel-invariant assertion recorded inside `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantCheckResult {
    /// Stable machine-readable check name (for example `"ambient_bar_non_blank"`).
    pub name: String,
    /// `true` when the invariant succeeded.
    pub passed: bool,
    /// Concise diagnostic measurements explaining the pass or failure.
    pub detail: String,
}

impl InvariantCheckResult {
    /// Serializes this invariant check result into a `JsonValue::Object`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("name".into(), JsonValue::String(self.name.clone()));
        map.insert("passed".into(), JsonValue::Bool(self.passed));
        map.insert("detail".into(), JsonValue::String(self.detail.clone()));
        JsonValue::Object(map)
    }
}

/// Per-shot manifest metadata and invariant check results written to `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeShotReport {
    /// Logical shot identifier (for example `"01-default-expanded"`).
    pub name: String,
    /// Output PNG filename relative to `--out-dir` (for example `"01-default-expanded.png"`).
    pub file: String,
    /// Encoded PNG byte length written to disk.
    pub png_bytes: usize,
    /// Physical captured image width in pixels.
    pub pixel_width: u32,
    /// Physical captured image height in pixels.
    pub pixel_height: u32,
    /// Elapsed wall-clock milliseconds spent transitioning, capturing, verifying, and writing this shot.
    pub elapsed_ms: u64,
    /// `true` iff every check in `checks` passed.
    pub checks_passed: bool,
    /// Ordered list of pixel-invariant checks executed on this shot.
    pub checks: Vec<InvariantCheckResult>,
}

impl SmokeShotReport {
    /// Serializes this shot report into a `JsonValue::Object`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("name".into(), JsonValue::String(self.name.clone()));
        map.insert("file".into(), JsonValue::String(self.file.clone()));
        map.insert(
            "png_bytes".into(),
            JsonValue::Integer(i64::try_from(self.png_bytes).unwrap_or(i64::MAX)),
        );
        map.insert(
            "pixel_width".into(),
            JsonValue::Integer(i64::from(self.pixel_width)),
        );
        map.insert(
            "pixel_height".into(),
            JsonValue::Integer(i64::from(self.pixel_height)),
        );
        map.insert(
            "elapsed_ms".into(),
            JsonValue::Integer(i64::try_from(self.elapsed_ms).unwrap_or(i64::MAX)),
        );
        map.insert("checks_passed".into(), JsonValue::Bool(self.checks_passed));
        map.insert(
            "checks".into(),
            JsonValue::Array(
                self.checks
                    .iter()
                    .map(InvariantCheckResult::to_json)
                    .collect(),
            ),
        );
        JsonValue::Object(map)
    }
}

/// Top-level `manifest.json` report summarizing a full `owo-mux-smoke` verification run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeManifest {
    /// Requested logical window width in points.
    pub width: u32,
    /// Requested logical window height in points.
    pub height: u32,
    /// Detected HiDPI backing scale factor (`1` or `2`).
    pub backing_scale: u32,
    /// Total end-to-end elapsed milliseconds across all shots.
    pub total_elapsed_ms: u64,
    /// `true` iff every shot reported `checks_passed == true` and at least one shot ran.
    pub all_passed: bool,
    /// Ordered per-shot reports matching the capture sequence.
    pub shots: Vec<SmokeShotReport>,
}

impl SmokeManifest {
    /// Serializes this manifest into a `JsonValue::Object`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("width".into(), JsonValue::Integer(i64::from(self.width)));
        map.insert("height".into(), JsonValue::Integer(i64::from(self.height)));
        map.insert(
            "backing_scale".into(),
            JsonValue::Integer(i64::from(self.backing_scale)),
        );
        map.insert(
            "total_elapsed_ms".into(),
            JsonValue::Integer(i64::try_from(self.total_elapsed_ms).unwrap_or(i64::MAX)),
        );
        map.insert("all_passed".into(), JsonValue::Bool(self.all_passed));
        map.insert(
            "shots".into(),
            JsonValue::Array(self.shots.iter().map(SmokeShotReport::to_json).collect()),
        );
        JsonValue::Object(map)
    }

    /// Serializes this manifest into human-readable indented RFC 8259 JSON with a trailing newline.
    pub fn to_pretty_json_string(&self) -> String {
        let mut out = format_pretty_json(&self.to_json(), 0);
        out.push('\n');
        out
    }
}

/// Decodes an RGBA8 PNG byte slice into a validated `DecodedRgbaImage` (`RULE-025`).
pub fn decode_rgba_png(png_bytes: &[u8]) -> Result<DecodedRgbaImage, CoreError> {
    let decoder = png::Decoder::new(Cursor::new(png_bytes));
    let mut reader = decoder.read_info().map_err(|err| {
        CoreError::backend("smoke_checks", format!("PNG header decode failed: {err}"))
    })?;
    let buf_size = reader.output_buffer_size().ok_or_else(|| {
        CoreError::backend(
            "smoke_checks",
            "PNG decoder output_buffer_size returned None",
        )
    })?;
    let mut buffer = vec![0u8; buf_size];
    let info = reader.next_frame(&mut buffer).map_err(|err| {
        CoreError::backend("smoke_checks", format!("PNG frame decode failed: {err}"))
    })?;

    if info.width == 0 || info.height == 0 {
        return Err(CoreError::backend(
            "smoke_checks",
            format!(
                "decoded PNG has zero dimensions ({}x{})",
                info.width, info.height
            ),
        ));
    }
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(CoreError::backend(
            "smoke_checks",
            format!(
                "expected 8-bit RGBA PNG, got {:?} {:?}",
                info.color_type, info.bit_depth
            ),
        ));
    }
    let expected_bytes = usize::try_from(info.width)
        .ok()
        .and_then(|w| {
            usize::try_from(info.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|pixels| pixels.checked_mul(RGBA_BYTES_PER_PIXEL))
        .ok_or_else(|| CoreError::backend("smoke_checks", "PNG byte length overflowed usize"))?;
    let actual_bytes = info.buffer_size();
    if actual_bytes != expected_bytes || buffer.len() < expected_bytes {
        return Err(CoreError::backend(
            "smoke_checks",
            format!(
                "decoded PNG byte length ({actual_bytes}) did not match {}x{}x4 ({expected_bytes})",
                info.width, info.height
            ),
        ));
    }
    buffer.truncate(expected_bytes);

    Ok(DecodedRgbaImage {
        width: info.width,
        height: info.height,
        rgba: buffer,
    })
}

/// Validates that physical dimensions are an integer HiDPI multiple (`1x..=4x`) of logical dimensions.
pub fn infer_backing_scale(
    logical_width: u32,
    logical_height: u32,
    pixel_width: u32,
    pixel_height: u32,
) -> Result<u32, String> {
    if logical_width == 0 || logical_height == 0 || pixel_width == 0 || pixel_height == 0 {
        return Err(format!(
            "dimensions must be non-zero (logical={logical_width}x{logical_height}, physical={pixel_width}x{pixel_height})"
        ));
    }
    if !pixel_width.is_multiple_of(logical_width) || !pixel_height.is_multiple_of(logical_height) {
        return Err(format!(
            "physical {pixel_width}x{pixel_height} is not an integer multiple of logical {logical_width}x{logical_height}"
        ));
    }
    let scale_x = pixel_width / logical_width;
    let scale_y = pixel_height / logical_height;
    if scale_x != scale_y || scale_x == 0 || scale_x > MAX_BACKING_SCALE {
        return Err(format!(
            "unexpected backing scale ({scale_x}x, {scale_y}x) for logical {logical_width}x{logical_height} vs physical {pixel_width}x{pixel_height}"
        ));
    }
    Ok(scale_x)
}

/// Computes distinct RGB color count and BT.601 luminance variance inside `rect`.
pub fn compute_region_stats(
    image: &DecodedRgbaImage,
    rect: PixelRect,
) -> Result<RegionStats, CoreError> {
    validate_rect_in_image(image, rect)?;

    let mut colors: HashSet<u32> = HashSet::new();
    let mut count: usize = 0;
    let mut mean_luma: f64 = 0.0;
    let mut m2_luma: f64 = 0.0;

    let img_width = image.width as usize;
    for row in rect.y..rect.y + rect.height {
        let row_offset = (row as usize) * img_width;
        for col in rect.x..rect.x + rect.width {
            let idx = (row_offset + col as usize) * RGBA_BYTES_PER_PIXEL;
            let r = image.rgba[idx];
            let g = image.rgba[idx + 1];
            let b = image.rgba[idx + 2];
            let packed = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
            colors.insert(packed);

            let luma = LUMA_RED_WEIGHT * f64::from(r)
                + LUMA_GREEN_WEIGHT * f64::from(g)
                + LUMA_BLUE_WEIGHT * f64::from(b);
            count += 1;
            let delta = luma - mean_luma;
            mean_luma += delta / (count as f64);
            let delta2 = luma - mean_luma;
            m2_luma += delta * delta2;
        }
    }

    let variance = if count > 0 {
        m2_luma / (count as f64)
    } else {
        0.0
    };
    Ok(RegionStats {
        pixel_count: count,
        distinct_rgb_colors: colors.len(),
        luminance_variance: variance,
    })
}

/// Computes pixel difference statistics between `baseline` and `candidate` inside the same `PixelRect`.
pub fn compute_region_diff(
    baseline: &DecodedRgbaImage,
    candidate: &DecodedRgbaImage,
    rect: PixelRect,
) -> Result<RegionDiff, CoreError> {
    if baseline.width != candidate.width || baseline.height != candidate.height {
        return Err(CoreError::backend(
            "smoke_checks",
            format!(
                "cannot diff images of mismatched dimensions ({}x{} vs {}x{})",
                baseline.width, baseline.height, candidate.width, candidate.height
            ),
        ));
    }
    validate_rect_in_image(baseline, rect)?;

    let mut pixel_count: usize = 0;
    let mut changed_pixels: usize = 0;
    let mut total_abs_diff: u64 = 0;

    let img_width = baseline.width as usize;
    for row in rect.y..rect.y + rect.height {
        let row_offset = (row as usize) * img_width;
        for col in rect.x..rect.x + rect.width {
            let idx = (row_offset + col as usize) * RGBA_BYTES_PER_PIXEL;
            let dr = baseline.rgba[idx].abs_diff(candidate.rgba[idx]);
            let dg = baseline.rgba[idx + 1].abs_diff(candidate.rgba[idx + 1]);
            let db = baseline.rgba[idx + 2].abs_diff(candidate.rgba[idx + 2]);
            let max_delta = dr.max(dg).max(db);
            if max_delta >= PIXEL_DIFF_CHANNEL_THRESHOLD {
                changed_pixels += 1;
            }
            total_abs_diff += u64::from(dr) + u64::from(dg) + u64::from(db);
            pixel_count += 1;
        }
    }

    let changed_ratio = if pixel_count > 0 {
        (changed_pixels as f64) / (pixel_count as f64)
    } else {
        0.0
    };
    let mean_abs_channel_diff = if pixel_count > 0 {
        (total_abs_diff as f64) / ((pixel_count as f64) * 3.0)
    } else {
        0.0
    };
    Ok(RegionDiff {
        pixel_count,
        changed_pixels,
        changed_ratio,
        mean_abs_channel_diff,
    })
}

/// Compares two crops inside the same image across their overlapping `(min_width, min_height)` sub-box.
pub fn compute_cross_crop_diff(
    image: &DecodedRgbaImage,
    rect_a: PixelRect,
    rect_b: PixelRect,
) -> Result<RegionDiff, CoreError> {
    validate_rect_in_image(image, rect_a)?;
    validate_rect_in_image(image, rect_b)?;

    let width = rect_a.width.min(rect_b.width);
    let height = rect_a.height.min(rect_b.height);
    if width == 0 || height == 0 {
        return Err(CoreError::backend(
            "smoke_checks",
            "cross-crop comparison requires non-empty rectangles",
        ));
    }

    let mut pixel_count: usize = 0;
    let mut changed_pixels: usize = 0;
    let mut total_abs_diff: u64 = 0;
    let img_width = image.width as usize;

    for dy in 0..height {
        let row_a = ((rect_a.y + dy) as usize) * img_width;
        let row_b = ((rect_b.y + dy) as usize) * img_width;
        for dx in 0..width {
            let idx_a = (row_a + (rect_a.x + dx) as usize) * RGBA_BYTES_PER_PIXEL;
            let idx_b = (row_b + (rect_b.x + dx) as usize) * RGBA_BYTES_PER_PIXEL;
            let dr = image.rgba[idx_a].abs_diff(image.rgba[idx_b]);
            let dg = image.rgba[idx_a + 1].abs_diff(image.rgba[idx_b + 1]);
            let db = image.rgba[idx_a + 2].abs_diff(image.rgba[idx_b + 2]);
            let max_delta = dr.max(dg).max(db);
            if max_delta >= PIXEL_DIFF_CHANNEL_THRESHOLD {
                changed_pixels += 1;
            }
            total_abs_diff += u64::from(dr) + u64::from(dg) + u64::from(db);
            pixel_count += 1;
        }
    }

    let changed_ratio = (changed_pixels as f64) / (pixel_count as f64);
    let mean_abs_channel_diff = (total_abs_diff as f64) / ((pixel_count as f64) * 3.0);
    Ok(RegionDiff {
        pixel_count,
        changed_pixels,
        changed_ratio,
        mean_abs_channel_diff,
    })
}

/// Runs the Ambient bar non-blank invariant (`>= 16` distinct RGB colors and non-zero luminance variance).
pub fn check_ambient_bar_non_blank(
    image: &DecodedRgbaImage,
    ambient_rect: PixelRect,
) -> Result<InvariantCheckResult, CoreError> {
    let stats = compute_region_stats(image, ambient_rect)?;
    let passed =
        stats.distinct_rgb_colors >= MIN_AMBIENT_DISTINCT_COLORS && stats.luminance_variance > 0.0;
    Ok(InvariantCheckResult {
        name: "ambient_bar_non_blank".into(),
        passed,
        detail: format!(
            "distinct_colors={} (min={MIN_AMBIENT_DISTINCT_COLORS}), luma_variance={:.2} (>0), rect={}x{}@{},{}",
            stats.distinct_rgb_colors,
            stats.luminance_variance,
            ambient_rect.width,
            ambient_rect.height,
            ambient_rect.x,
            ambient_rect.y
        ),
    })
}

/// Runs the bottom Artifact hover preview non-blank invariant (`>= 16` distinct RGB colors and non-zero luminance variance).
pub fn check_artifact_hover_preview_non_blank(
    image: &DecodedRgbaImage,
    preview_rect: PixelRect,
) -> Result<InvariantCheckResult, CoreError> {
    let stats = compute_region_stats(image, preview_rect)?;
    let passed = stats.distinct_rgb_colors >= MIN_ARTIFACT_PREVIEW_DISTINCT_COLORS
        && stats.luminance_variance > 0.0;
    Ok(InvariantCheckResult {
        name: "artifact_hover_preview_non_blank".into(),
        passed,
        detail: format!(
            "distinct_colors={} (min={MIN_ARTIFACT_PREVIEW_DISTINCT_COLORS}), luma_variance={:.2} (>0), rect={}x{}@{},{}",
            stats.distinct_rgb_colors,
            stats.luminance_variance,
            preview_rect.width,
            preview_rect.height,
            preview_rect.x,
            preview_rect.y
        ),
    })
}

/// Runs a panel non-blank invariant (`>= 8` distinct RGB colors and non-zero luminance variance).
pub fn check_panel_non_blank(
    check_name: &str,
    image: &DecodedRgbaImage,
    rect: PixelRect,
) -> Result<InvariantCheckResult, CoreError> {
    let stats = compute_region_stats(image, rect)?;
    let passed =
        stats.distinct_rgb_colors >= MIN_PANEL_DISTINCT_COLORS && stats.luminance_variance > 0.0;
    Ok(InvariantCheckResult {
        name: check_name.into(),
        passed,
        detail: format!(
            "distinct_colors={} (min={MIN_PANEL_DISTINCT_COLORS}), luma_variance={:.2} (>0)",
            stats.distinct_rgb_colors, stats.luminance_variance
        ),
    })
}

/// Runs a pairwise panel-contrast invariant ensuring two major UI regions are not identical copies.
pub fn check_panels_distinct(
    check_name: &str,
    image: &DecodedRgbaImage,
    rect_a: PixelRect,
    rect_b: PixelRect,
) -> Result<InvariantCheckResult, CoreError> {
    let diff = compute_cross_crop_diff(image, rect_a, rect_b)?;
    let passed = diff.changed_ratio >= MIN_PANEL_CONTRAST_DIFF_RATIO;
    Ok(InvariantCheckResult {
        name: check_name.into(),
        passed,
        detail: format!(
            "changed_ratio={:.4} (min={MIN_PANEL_CONTRAST_DIFF_RATIO:.2}), mean_channel_diff={:.2}",
            diff.changed_ratio, diff.mean_abs_channel_diff
        ),
    })
}

/// Runs a frame-to-frame region delta invariant comparing `candidate` against `baseline`.
pub fn check_region_delta(
    check_name: &str,
    baseline: &DecodedRgbaImage,
    candidate: &DecodedRgbaImage,
    rect: PixelRect,
    min_changed_ratio: f64,
) -> Result<InvariantCheckResult, CoreError> {
    let diff = compute_region_diff(baseline, candidate, rect)?;
    let passed = diff.changed_ratio >= min_changed_ratio;
    Ok(InvariantCheckResult {
        name: check_name.into(),
        passed,
        detail: format!(
            "changed_ratio={:.4} (min={min_changed_ratio:.2}), changed_pixels={}/{}, mean_channel_diff={:.2}",
            diff.changed_ratio, diff.changed_pixels, diff.pixel_count, diff.mean_abs_channel_diff
        ),
    })
}

/// Canonical layout geometry for evaluating `owo-mux-smoke` pixel invariants against `theme.rs` constants (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmokeLayoutRegions {
    /// Center top `56 px` Ambient bar strip between Sidebar and Right Drawer.
    pub ambient_bar: PixelRect,
    /// Left expanded Sidebar column (`0..264 px`).
    pub sidebar: PixelRect,
    /// Center Terminal viewport below the Ambient bar and above the Status Bar.
    pub terminal: PixelRect,
    /// Right open Drawer column (`width - right_drawer_width..width`).
    pub right_drawer: PixelRect,
    /// Full viewport rectangle for full-window modal comparisons.
    pub full_frame: PixelRect,
    /// Upper-third centered Command Palette card region (`Cmd+K`).
    pub command_palette: PixelRect,
    /// Floating Buddy Character Picker region anchored beside the Sidebar.
    pub buddy_picker: PixelRect,
    /// Floating Ambient Style Picker popover region beneath the Ambient bar.
    pub ambient_popover: PixelRect,
    /// Bottom-pinned 16:10 Artifact hover preview desktop thumbnail inside the open Right Drawer.
    pub artifact_hover_preview: PixelRect,
}

impl SmokeLayoutRegions {
    /// Computes physical pixel inspection regions from logical viewport dimensions and `backing_scale`.
    pub fn compute(
        logical_width: u32,
        logical_height: u32,
        backing_scale: u32,
        image_width: u32,
        image_height: u32,
    ) -> Result<Self, CoreError> {
        let sidebar_w = SIDEBAR_WIDTH_PX.round() as u32;
        let right_drawer_w = clamp_right_drawer_width_px(
            default_right_drawer_width_px(RightDrawerTab::Tickets),
            RightDrawerTab::Tickets,
            logical_width as f32,
            SIDEBAR_WIDTH_PX,
        )
        .round() as u32;
        let ambient_h = AMBIENT_SLIVER_HEIGHT_PX.round() as u32;
        let center_x = sidebar_w;
        let center_w = logical_width
            .saturating_sub(sidebar_w)
            .saturating_sub(right_drawer_w);
        let right_x = logical_width.saturating_sub(right_drawer_w);

        let ambient_bar = PixelRect::from_logical_clamped(
            center_x.saturating_add(AMBIENT_CROP_INSET_PX),
            AMBIENT_CROP_INSET_PX,
            center_w.saturating_sub(AMBIENT_CROP_INSET_PX.saturating_mul(2)),
            ambient_h.saturating_sub(AMBIENT_CROP_INSET_PX.saturating_mul(2)),
            backing_scale,
            image_width,
            image_height,
        )?;
        let sidebar = PixelRect::from_logical_clamped(
            0,
            0,
            sidebar_w,
            logical_height,
            backing_scale,
            image_width,
            image_height,
        )?;
        let terminal = PixelRect::from_logical_clamped(
            center_x,
            ambient_h,
            center_w,
            logical_height
                .saturating_sub(ambient_h)
                .saturating_sub(TERMINAL_BOTTOM_STATUS_MARGIN_PX),
            backing_scale,
            image_width,
            image_height,
        )?;
        let right_drawer = PixelRect::from_logical_clamped(
            right_x,
            0,
            right_drawer_w,
            logical_height,
            backing_scale,
            image_width,
            image_height,
        )?;
        let full_frame = PixelRect::from_logical_clamped(
            0,
            0,
            logical_width,
            logical_height,
            backing_scale,
            image_width,
            image_height,
        )?;

        let palette_w = (COMMAND_PALETTE_MAX_WIDTH_PX.round() as u32).min(logical_width);
        let palette_x = logical_width.saturating_sub(palette_w) / 2;
        let palette_y = COMMAND_PALETTE_TOP_OFFSET_PX.round() as u32;
        let palette_h = (COMMAND_PALETTE_MAX_HEIGHT_PX.round() as u32)
            .min(logical_height.saturating_sub(palette_y));
        let command_palette = PixelRect::from_logical_clamped(
            palette_x,
            palette_y,
            palette_w,
            palette_h,
            backing_scale,
            image_width,
            image_height,
        )?;

        let buddy_w = BUDDY_PICKER_REGION_WIDTH_PX.min(logical_width.saturating_sub(sidebar_w));
        let buddy_h =
            logical_height.saturating_sub(BUDDY_PICKER_VERTICAL_INSET_PX.saturating_mul(2));
        let buddy_picker = PixelRect::from_logical_clamped(
            sidebar_w,
            BUDDY_PICKER_VERTICAL_INSET_PX,
            buddy_w,
            buddy_h,
            backing_scale,
            image_width,
            image_height,
        )?;

        let popover_h =
            AMBIENT_POPOVER_REGION_HEIGHT_PX.min(logical_height.saturating_sub(ambient_h));
        let ambient_popover = PixelRect::from_logical_clamped(
            center_x,
            ambient_h,
            center_w,
            popover_h,
            backing_scale,
            image_width,
            image_height,
        )?;

        let divider_w = RIGHT_DRAWER_DIVIDER_WIDTH_PX.round() as u32;
        let status_h = STATUS_BAR_HEIGHT_PX.round() as u32;
        let drawer_body_w = (right_drawer_w as f32 - RIGHT_DRAWER_DIVIDER_WIDTH_PX).max(0.0);
        let drawer_body_h =
            (logical_height as f32 - PANEL_HEADER_HEIGHT_PX - STATUS_BAR_HEIGHT_PX).max(0.0);
        let preview_layout = compute_artifact_preview_layout(drawer_body_w, drawer_body_h);
        let preview_w = (preview_layout.preview_width_px.round() as u32)
            .saturating_sub(ARTIFACT_PREVIEW_BORDER_INSET_PX.saturating_mul(2))
            .max(1);
        let preview_h = (preview_layout.preview_height_px.round() as u32)
            .saturating_sub(ARTIFACT_PREVIEW_BORDER_INSET_PX.saturating_mul(2))
            .max(1);
        let preview_x = right_x
            .saturating_add(divider_w)
            .saturating_add(ARTIFACT_PREVIEW_CONTAINER_PADDING_PX)
            .saturating_add(ARTIFACT_PREVIEW_BORDER_INSET_PX);
        let preview_bottom_y = logical_height
            .saturating_sub(status_h)
            .saturating_sub(ARTIFACT_PREVIEW_CONTAINER_PADDING_PX);
        let preview_y = preview_bottom_y
            .saturating_sub(preview_layout.preview_height_px.round() as u32)
            .saturating_add(ARTIFACT_PREVIEW_BORDER_INSET_PX);
        let artifact_hover_preview = PixelRect::from_logical_clamped(
            preview_x,
            preview_y,
            preview_w,
            preview_h,
            backing_scale,
            image_width,
            image_height,
        )?;

        Ok(Self {
            ambient_bar,
            sidebar,
            terminal,
            right_drawer,
            full_frame,
            command_palette,
            buddy_picker,
            ambient_popover,
            artifact_hover_preview,
        })
    }
}

/// Evaluates all baseline pixel invariants required on `01-default-expanded.png`.
pub fn evaluate_baseline_shot_checks(
    image: &DecodedRgbaImage,
    logical_width: u32,
    logical_height: u32,
    backing_scale: u32,
    regions: &SmokeLayoutRegions,
) -> Result<Vec<InvariantCheckResult>, CoreError> {
    let expected_w = logical_width.saturating_mul(backing_scale);
    let expected_h = logical_height.saturating_mul(backing_scale);
    let dims_ok = image.width == expected_w && image.height == expected_h;

    Ok(vec![
        InvariantCheckResult {
            name: "dimensions".into(),
            passed: dims_ok,
            detail: format!(
                "{}x{} (expected {expected_w}x{expected_h}, backing_scale={backing_scale})",
                image.width, image.height
            ),
        },
        check_ambient_bar_non_blank(image, regions.ambient_bar)?,
        check_panel_non_blank("sidebar_not_blank", image, regions.sidebar)?,
        check_panel_non_blank("terminal_not_blank", image, regions.terminal)?,
        check_panel_non_blank("right_drawer_not_blank", image, regions.right_drawer)?,
        check_panels_distinct(
            "panels_distinct_sidebar_vs_terminal",
            image,
            regions.sidebar,
            regions.terminal,
        )?,
        check_panels_distinct(
            "panels_distinct_sidebar_vs_right_drawer",
            image,
            regions.sidebar,
            regions.right_drawer,
        )?,
        check_panels_distinct(
            "panels_distinct_terminal_vs_right_drawer",
            image,
            regions.terminal,
            regions.right_drawer,
        )?,
    ])
}

/// Expected invariant comparison class for non-baseline cockpit smoke shots (`02`–`13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotDeltaKind {
    /// Condensed 60 px Sidebar rail (`02`).
    CondensedSidebar,
    /// Completely hidden `0 px` Right Context Drawer + breathing `⌘B` outline (`03`).
    RightDrawerSliver,
    /// Right Drawer switched from Tickets to Artifacts (`04`).
    ArtifactsTab,
    /// Full-window modal overlay (`05` Kanban, `06` Ticket Detail, `07` System Monitor, `09` Session Tracker).
    FullWindowModal,
    /// Centered upper-third Command Palette modal (`08`).
    CommandPaletteModal,
    /// Floating Buddy Character Picker anchored beside Sidebar (`10`).
    BuddyPickerPopover,
    /// Floating Ambient Style Picker popover beneath Ambient bar (`11`).
    AmbientStylePopover,
    /// Bottom-pinned full-desktop `1440×900` Artifact hover preview compared against `04-artifacts-tab` (`12`).
    ArtifactHoverPreview,
    /// Live `TerminalSettingsUpdate` styling + `Assembly Line` Ambient preset compared against baseline (`13`).
    TerminalStyling,
    /// Right Drawer switched to the auto-detected `OwO Speak` `Dictation` 3rd tab (`15`).
    SpeakDictationTab,
    /// Center Stage switched from Terminal to `owo-ui://mux/` (`Settings` active in Left Sidebar `MENUS`) (`16`).
    CenterStageOwOUi,
    /// Minecraft F3-style translucent Debug HUD overlay + live frame graph + benchmark card over Terminal (`17`).
    DebugF3Hud,
}

/// Evaluates dimension and delta invariants for a non-baseline smoke shot compared to `baseline`.
pub fn evaluate_delta_shot_checks(
    baseline: &DecodedRgbaImage,
    candidate: &DecodedRgbaImage,
    logical_width: u32,
    logical_height: u32,
    backing_scale: u32,
    regions: &SmokeLayoutRegions,
    kind: ShotDeltaKind,
) -> Result<Vec<InvariantCheckResult>, CoreError> {
    let expected_w = logical_width.saturating_mul(backing_scale);
    let expected_h = logical_height.saturating_mul(backing_scale);
    let dims_ok = candidate.width == expected_w && candidate.height == expected_h;

    let mut checks = vec![InvariantCheckResult {
        name: "dimensions".into(),
        passed: dims_ok,
        detail: format!(
            "{}x{} (expected {expected_w}x{expected_h}, backing_scale={backing_scale})",
            candidate.width, candidate.height
        ),
    }];

    if !dims_ok {
        checks.push(InvariantCheckResult {
            name: "delta_skipped_due_to_dimension_mismatch".into(),
            passed: false,
            detail: format!(
                "candidate {}x{} did not match baseline {}x{}",
                candidate.width, candidate.height, baseline.width, baseline.height
            ),
        });
        return Ok(checks);
    }

    let delta_check = match kind {
        ShotDeltaKind::CondensedSidebar => check_region_delta(
            "left_sidebar_transition_delta",
            baseline,
            candidate,
            regions.sidebar,
            MIN_LAYOUT_TRANSITION_DIFF_RATIO,
        )?,
        ShotDeltaKind::RightDrawerSliver => check_region_delta(
            "right_drawer_sliver_transition_delta",
            baseline,
            candidate,
            regions.right_drawer,
            MIN_LAYOUT_TRANSITION_DIFF_RATIO,
        )?,
        ShotDeltaKind::ArtifactsTab => check_region_delta(
            "right_drawer_artifacts_tab_delta",
            baseline,
            candidate,
            regions.right_drawer,
            MIN_TAB_SWITCH_DIFF_RATIO,
        )?,
        ShotDeltaKind::FullWindowModal => check_region_delta(
            "modal_overlay_delta",
            baseline,
            candidate,
            regions.full_frame,
            MIN_MODAL_OVERLAY_DIFF_RATIO,
        )?,
        ShotDeltaKind::CommandPaletteModal => check_region_delta(
            "command_palette_overlay_delta",
            baseline,
            candidate,
            regions.command_palette,
            MIN_MODAL_OVERLAY_DIFF_RATIO,
        )?,
        ShotDeltaKind::BuddyPickerPopover => check_region_delta(
            "buddy_picker_popover_delta",
            baseline,
            candidate,
            regions.buddy_picker,
            MIN_POPOVER_OVERLAY_DIFF_RATIO,
        )?,
        ShotDeltaKind::AmbientStylePopover => check_region_delta(
            "ambient_popover_delta",
            baseline,
            candidate,
            regions.ambient_popover,
            MIN_POPOVER_OVERLAY_DIFF_RATIO,
        )?,
        ShotDeltaKind::ArtifactHoverPreview => {
            checks.push(check_region_delta(
                "artifact_hover_preview_delta",
                baseline,
                candidate,
                regions.artifact_hover_preview,
                MIN_ARTIFACT_PREVIEW_DIFF_RATIO,
            )?);
            checks.push(check_artifact_hover_preview_non_blank(
                candidate,
                regions.artifact_hover_preview,
            )?);
            return Ok(checks);
        }
        ShotDeltaKind::TerminalStyling => {
            checks.push(check_region_delta(
                "terminal_styling_delta",
                baseline,
                candidate,
                regions.terminal,
                MIN_TERMINAL_STYLING_DIFF_RATIO,
            )?);
            checks.push(check_panel_non_blank(
                "terminal_styled_not_blank",
                candidate,
                regions.terminal,
            )?);
            checks.push(check_ambient_bar_non_blank(candidate, regions.ambient_bar)?);
            checks.push(check_region_delta(
                "ambient_assembly_line_delta",
                baseline,
                candidate,
                regions.ambient_bar,
                MIN_PANEL_CONTRAST_DIFF_RATIO,
            )?);
            return Ok(checks);
        }
        ShotDeltaKind::SpeakDictationTab => {
            checks.push(check_region_delta(
                "right_drawer_speak_dictation_tab_delta",
                baseline,
                candidate,
                regions.right_drawer,
                MIN_TAB_SWITCH_DIFF_RATIO,
            )?);
            checks.push(check_panel_non_blank(
                "right_drawer_speak_dictation_not_blank",
                candidate,
                regions.right_drawer,
            )?);
            return Ok(checks);
        }
        ShotDeltaKind::CenterStageOwOUi => {
            checks.push(check_region_delta(
                "center_stage_owo_ui_delta",
                baseline,
                candidate,
                regions.terminal,
                MIN_TERMINAL_STYLING_DIFF_RATIO,
            )?);
            checks.push(check_panel_non_blank(
                "center_stage_owo_ui_not_blank",
                candidate,
                regions.terminal,
            )?);
            checks.push(check_region_delta(
                "center_stage_owo_ui_sidebar_tab_delta",
                baseline,
                candidate,
                regions.sidebar,
                MIN_TAB_SWITCH_DIFF_RATIO,
            )?);
            return Ok(checks);
        }
        ShotDeltaKind::DebugF3Hud => {
            checks.push(check_region_delta(
                "debug_f3_hud_terminal_overlay_delta",
                baseline,
                candidate,
                regions.terminal,
                MIN_POPOVER_OVERLAY_DIFF_RATIO,
            )?);
            checks.push(check_panel_non_blank(
                "debug_f3_hud_terminal_not_blank",
                candidate,
                regions.terminal,
            )?);
            return Ok(checks);
        }
    };
    checks.push(delta_check);
    Ok(checks)
}

/// Evaluates exact scaled dimensions, color richness, and multi-region pixel contrast for an offscreen `SettingsWindow` capture (`14`).
pub fn evaluate_settings_window_checks(
    image: &DecodedRgbaImage,
    logical_width: u32,
    logical_height: u32,
    backing_scale: u32,
) -> Result<Vec<InvariantCheckResult>, CoreError> {
    let expected_w = logical_width.saturating_mul(backing_scale);
    let expected_h = logical_height.saturating_mul(backing_scale);
    let dims_ok = image.width == expected_w && image.height == expected_h;

    let mut checks = vec![InvariantCheckResult {
        name: "dimensions".into(),
        passed: dims_ok,
        detail: format!(
            "{}x{} (expected {expected_w}x{expected_h}, backing_scale={backing_scale})",
            image.width, image.height
        ),
    }];

    if !dims_ok {
        checks.push(InvariantCheckResult {
            name: "settings_checks_skipped_due_to_dimension_mismatch".into(),
            passed: false,
            detail: format!(
                "captured settings window {}x{} did not match expected {expected_w}x{expected_h}",
                image.width, image.height
            ),
        });
        return Ok(checks);
    }

    let full_rect = PixelRect::from_logical_clamped(
        0,
        0,
        logical_width,
        logical_height,
        backing_scale,
        image.width,
        image.height,
    )?;
    let full_stats = compute_region_stats(image, full_rect)?;
    let rich_ok = full_stats.distinct_rgb_colors >= MIN_SETTINGS_WINDOW_DISTINCT_COLORS
        && full_stats.luminance_variance > 0.0;
    checks.push(InvariantCheckResult {
        name: "settings_window_rich_color_variance".into(),
        passed: rich_ok,
        detail: format!(
            "distinct_colors={} (min={MIN_SETTINGS_WINDOW_DISTINCT_COLORS}), luma_variance={:.2} (>0)",
            full_stats.distinct_rgb_colors, full_stats.luminance_variance
        ),
    });

    let header_h = SETTINGS_WINDOW_HEADER_BAND_HEIGHT_PX
        .min(logical_height / 2)
        .max(1);
    let body_h = logical_height.saturating_sub(header_h).max(1);
    let header_rect = PixelRect::from_logical_clamped(
        0,
        0,
        logical_width,
        header_h,
        backing_scale,
        image.width,
        image.height,
    )?;
    let body_rect = PixelRect::from_logical_clamped(
        0,
        header_h,
        logical_width,
        body_h,
        backing_scale,
        image.width,
        image.height,
    )?;

    checks.push(check_panel_non_blank(
        "settings_header_and_preview_not_blank",
        image,
        header_rect,
    )?);
    checks.push(check_panel_non_blank(
        "settings_controls_body_not_blank",
        image,
        body_rect,
    )?);
    checks.push(check_panels_distinct(
        "settings_regions_distinct",
        image,
        header_rect,
        body_rect,
    )?);
    Ok(checks)
}

/// Writes `bytes` atomically to `path` via a sibling temp file and rename, removing the temp file on error (`RULE-025`, `RULE-044`).
pub fn write_file_atomically(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let parent = path.parent().ok_or_else(|| {
        CoreError::backend(
            "smoke_checks",
            format!("output path has no parent directory: {}", path.display()),
        )
    })?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            CoreError::backend(
                "smoke_checks",
                format!("output path has no valid filename: {}", path.display()),
            )
        })?;
    let seq = NEXT_ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_outcome = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_outcome {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::backend(
            "smoke_checks",
            format!("failed to write temp file {}: {err}", tmp_path.display()),
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::backend(
            "smoke_checks",
            format!(
                "failed to atomically rename {} -> {}: {err}",
                tmp_path.display(),
                path.display()
            ),
        ));
    }
    Ok(())
}

/// Validates that `rect` is non-empty and fits completely within `image`.
fn validate_rect_in_image(image: &DecodedRgbaImage, rect: PixelRect) -> Result<(), CoreError> {
    if rect.width == 0 || rect.height == 0 {
        return Err(CoreError::backend(
            "smoke_checks",
            format!(
                "region rect must be non-empty (got {}x{})",
                rect.width, rect.height
            ),
        ));
    }
    let end_x = rect
        .x
        .checked_add(rect.width)
        .ok_or_else(|| CoreError::backend("smoke_checks", "region x + width overflowed u32"))?;
    let end_y = rect
        .y
        .checked_add(rect.height)
        .ok_or_else(|| CoreError::backend("smoke_checks", "region y + height overflowed u32"))?;
    if end_x > image.width || end_y > image.height {
        return Err(CoreError::backend(
            "smoke_checks",
            format!(
                "region ({},{} {}x{}) exceeds image bounds {}x{}",
                rect.x, rect.y, rect.width, rect.height, image.width, image.height
            ),
        ));
    }
    Ok(())
}

/// Formats a `JsonValue` with 2-space indentation for human-readable `manifest.json` output.
fn format_pretty_json(value: &JsonValue, indent_level: usize) -> String {
    match value {
        JsonValue::Null
        | JsonValue::Bool(_)
        | JsonValue::Integer(_)
        | JsonValue::Float(_)
        | JsonValue::String(_) => value.to_json_string(),
        JsonValue::Array(items) => {
            if items.is_empty() {
                return "[]".into();
            }
            let child_indent = "  ".repeat(indent_level + 1);
            let close_indent = "  ".repeat(indent_level);
            let mut out = String::from("[\n");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&child_indent);
                out.push_str(&format_pretty_json(item, indent_level + 1));
            }
            out.push('\n');
            out.push_str(&close_indent);
            out.push(']');
            out
        }
        JsonValue::Object(map) => {
            if map.is_empty() {
                return "{}".into();
            }
            let child_indent = "  ".repeat(indent_level + 1);
            let close_indent = "  ".repeat(indent_level);
            let mut out = String::from("{\n");
            for (index, (key, val)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&child_indent);
                out.push_str(&JsonValue::String(key.clone()).to_json_string());
                out.push_str(": ");
                out.push_str(&format_pretty_json(val, indent_level + 1));
            }
            out.push('\n');
            out.push_str(&close_indent);
            out.push('}');
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use owo_mux_core::{CoreError, parse_json};

    use super::{
        DEFAULT_SMOKE_HEIGHT_PX, DEFAULT_SMOKE_WIDTH_PX, DecodedRgbaImage, InvariantCheckResult,
        PixelRect, ShotDeltaKind, SmokeCliAction, SmokeCliConfig, SmokeLayoutRegions,
        SmokeManifest, SmokeShotReport, check_ambient_bar_non_blank, check_panel_non_blank,
        check_panels_distinct, decode_rgba_png, evaluate_baseline_shot_checks,
        evaluate_delta_shot_checks, evaluate_settings_window_checks, infer_backing_scale,
        parse_smoke_cli_args, smoke_cli_usage_text, write_file_atomically,
    };
    use crate::macos_capture::encode_rgba_png;

    fn solid_image(width: u32, height: u32, rgba: [u8; 4]) -> DecodedRgbaImage {
        let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for _ in 0..(width as usize) * (height as usize) {
            pixels.extend_from_slice(&rgba);
        }
        DecodedRgbaImage {
            width,
            height,
            rgba: pixels,
        }
    }

    fn gradient_image(width: u32, height: u32, seed: u8) -> DecodedRgbaImage {
        let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..height {
            for x in 0..width {
                let r = ((x.wrapping_mul(3) + u32::from(seed)) & 0xFF) as u8;
                let g = ((y.wrapping_mul(5) + u32::from(seed).wrapping_mul(2)) & 0xFF) as u8;
                let b = (((x + y).wrapping_mul(7) + u32::from(seed).wrapping_mul(3)) & 0xFF) as u8;
                pixels.extend_from_slice(&[r, g, b, 0xFF]);
            }
        }
        DecodedRgbaImage {
            width,
            height,
            rgba: pixels,
        }
    }

    #[test]
    fn cli_args_parse_valid_defaults_overrides_and_help() -> Result<(), String> {
        let default_action =
            parse_smoke_cli_args(["owo-mux-smoke", "--out-dir", "/workspace/smoke-out"])?;
        assert_eq!(
            default_action,
            SmokeCliAction::Run(SmokeCliConfig {
                out_dir: PathBuf::from("/workspace/smoke-out"),
                width: DEFAULT_SMOKE_WIDTH_PX,
                height: DEFAULT_SMOKE_HEIGHT_PX,
            })
        );

        let override_action = parse_smoke_cli_args([
            "owo-mux-smoke",
            "--out-dir=/workspace/custom",
            "--width",
            "1600",
            "--height=1000",
        ])?;
        assert_eq!(
            override_action,
            SmokeCliAction::Run(SmokeCliConfig {
                out_dir: PathBuf::from("/workspace/custom"),
                width: 1600,
                height: 1000,
            })
        );

        assert_eq!(
            parse_smoke_cli_args(["owo-mux-smoke", "--help"])?,
            SmokeCliAction::Help
        );
        assert_eq!(
            parse_smoke_cli_args(["owo-mux-smoke", "-h"])?,
            SmokeCliAction::Help
        );
        assert!(smoke_cli_usage_text().contains("--out-dir"));
        Ok(())
    }

    #[test]
    fn cli_args_reject_missing_empty_duplicate_unknown_and_out_of_range() {
        let invalid_cases: &[&[&str]] = &[
            &["owo-mux-smoke"],
            &["owo-mux-smoke", "--out-dir"],
            &["owo-mux-smoke", "--out-dir", "   "],
            &["owo-mux-smoke", "--out-dir", "/a", "--out-dir", "/b"],
            &["owo-mux-smoke", "--out-dir", "/a", "--width", "0"],
            &["owo-mux-smoke", "--out-dir", "/a", "--width", "100"],
            &["owo-mux-smoke", "--out-dir", "/a", "--width", "99999"],
            &["owo-mux-smoke", "--out-dir", "/a", "--width", "abc"],
            &["owo-mux-smoke", "--out-dir", "/a", "--height", "100"],
            &["owo-mux-smoke", "--out-dir", "/a", "--height", "99999"],
            &["owo-mux-smoke", "--out-dir", "/a", "--bogus"],
            &["owo-mux-smoke", "--out-dir", "/a", "extra-positional"],
        ];
        for case in invalid_cases {
            assert!(
                parse_smoke_cli_args(*case).is_err(),
                "expected invalid CLI args to fail: {case:?}"
            );
        }
    }

    #[test]
    fn png_roundtrip_decode_and_backing_scale_validation() -> Result<(), CoreError> {
        let img = gradient_image(32, 24, 11);
        let encoded = encode_rgba_png(&img.rgba, img.width, img.height)?;
        let decoded = decode_rgba_png(&encoded)?;
        assert_eq!(decoded, img);

        assert_eq!(infer_backing_scale(1440, 900, 1440, 900), Ok(1));
        assert_eq!(infer_backing_scale(1440, 900, 2880, 1800), Ok(2));
        assert!(infer_backing_scale(1440, 900, 1441, 900).is_err());
        assert!(infer_backing_scale(1440, 900, 2880, 900).is_err());
        assert!(infer_backing_scale(1440, 900, 0, 0).is_err());
        Ok(())
    }

    #[test]
    fn solid_blank_ambient_bar_fails_and_multicolor_gradient_passes() -> Result<(), CoreError> {
        let rect = PixelRect {
            x: 0,
            y: 0,
            width: 120,
            height: 40,
        };
        let blank = solid_image(120, 40, [0x11, 0x15, 0x1E, 0xFF]);
        let blank_check = check_ambient_bar_non_blank(&blank, rect)?;
        assert!(
            !blank_check.passed,
            "solid blank ambient bar must fail: {blank_check:?}"
        );

        let gradient = gradient_image(120, 40, 7);
        let gradient_check = check_ambient_bar_non_blank(&gradient, rect)?;
        assert!(
            gradient_check.passed,
            "multicolor gradient ambient bar must pass: {gradient_check:?}"
        );
        Ok(())
    }

    #[test]
    fn panel_contrast_rejects_blank_and_duplicate_panels() -> Result<(), CoreError> {
        let blank = solid_image(100, 40, [0x14, 0x18, 0x22, 0xFF]);
        let left = PixelRect {
            x: 0,
            y: 0,
            width: 50,
            height: 40,
        };
        let right = PixelRect {
            x: 50,
            y: 0,
            width: 50,
            height: 40,
        };
        assert!(!check_panel_non_blank("left", &blank, left)?.passed);
        assert!(!check_panels_distinct("left_vs_right", &blank, left, right)?.passed);

        let distinct = gradient_image(100, 40, 3);
        assert!(check_panel_non_blank("left", &distinct, left)?.passed);
        assert!(check_panels_distinct("left_vs_right", &distinct, left, right)?.passed);
        Ok(())
    }

    #[test]
    fn identical_frames_fail_modal_and_layout_delta_checks_while_changed_frames_pass()
    -> Result<(), CoreError> {
        let baseline = gradient_image(1440, 900, 5);
        let regions = SmokeLayoutRegions::compute(1440, 900, 1, 1440, 900)?;

        let baseline_checks = evaluate_baseline_shot_checks(&baseline, 1440, 900, 1, &regions)?;
        assert!(
            baseline_checks.iter().all(|c| c.passed),
            "expected rich gradient baseline to pass all checks: {baseline_checks:?}"
        );

        for kind in [
            ShotDeltaKind::CondensedSidebar,
            ShotDeltaKind::RightDrawerSliver,
            ShotDeltaKind::ArtifactsTab,
            ShotDeltaKind::FullWindowModal,
            ShotDeltaKind::CommandPaletteModal,
            ShotDeltaKind::BuddyPickerPopover,
            ShotDeltaKind::AmbientStylePopover,
            ShotDeltaKind::ArtifactHoverPreview,
            ShotDeltaKind::TerminalStyling,
            ShotDeltaKind::SpeakDictationTab,
        ] {
            let identical_checks =
                evaluate_delta_shot_checks(&baseline, &baseline, 1440, 900, 1, &regions, kind)?;
            assert!(
                identical_checks.iter().any(|c| !c.passed),
                "identical frame must fail delta check for {kind:?}"
            );

            let shifted = gradient_image(1440, 900, 99);
            let shifted_checks =
                evaluate_delta_shot_checks(&baseline, &shifted, 1440, 900, 1, &regions, kind)?;
            assert!(
                shifted_checks.iter().all(|c| c.passed),
                "changed frame must pass delta check for {kind:?}: {shifted_checks:?}"
            );
        }

        let solid_candidate = solid_image(1440, 900, [0x20, 0x24, 0x30, 0xFF]);
        let blank_preview_checks = evaluate_delta_shot_checks(
            &baseline,
            &solid_candidate,
            1440,
            900,
            1,
            &regions,
            ShotDeltaKind::ArtifactHoverPreview,
        )?;
        assert!(
            blank_preview_checks
                .iter()
                .any(|c| c.name == "artifact_hover_preview_non_blank" && !c.passed),
            "solid blank preview region must fail artifact_hover_preview_non_blank: {blank_preview_checks:?}"
        );

        let blank_styling_checks = evaluate_delta_shot_checks(
            &baseline,
            &solid_candidate,
            1440,
            900,
            1,
            &regions,
            ShotDeltaKind::TerminalStyling,
        )?;
        assert!(
            blank_styling_checks
                .iter()
                .any(|c| c.name == "terminal_styled_not_blank" && !c.passed),
            "solid blank terminal must fail terminal_styled_not_blank: {blank_styling_checks:?}"
        );
        assert!(
            blank_styling_checks
                .iter()
                .any(|c| c.name == "ambient_bar_non_blank" && !c.passed),
            "solid blank ambient bar must fail ambient_bar_non_blank: {blank_styling_checks:?}"
        );
        Ok(())
    }

    #[test]
    fn settings_window_checks_fail_blank_or_wrong_dimensions_and_pass_multicolor()
    -> Result<(), CoreError> {
        let blank = solid_image(580, 600, [0x14, 0x18, 0x22, 0xFF]);
        let blank_checks = evaluate_settings_window_checks(&blank, 580, 600, 1)?;
        assert!(
            blank_checks
                .iter()
                .any(|c| c.name == "settings_window_rich_color_variance" && !c.passed),
            "solid blank settings window must fail rich color check: {blank_checks:?}"
        );
        assert!(
            blank_checks
                .iter()
                .any(|c| c.name == "settings_regions_distinct" && !c.passed),
            "solid blank settings window must fail multi-region contrast check: {blank_checks:?}"
        );

        let multicolor_1x = gradient_image(580, 600, 13);
        let pass_1x = evaluate_settings_window_checks(&multicolor_1x, 580, 600, 1)?;
        assert!(
            pass_1x.iter().all(|c| c.passed),
            "multicolor 580x600 @1x settings window must pass all checks: {pass_1x:?}"
        );

        let multicolor_2x = gradient_image(1160, 1200, 29);
        let pass_2x = evaluate_settings_window_checks(&multicolor_2x, 580, 600, 2)?;
        assert!(
            pass_2x.iter().all(|c| c.passed),
            "multicolor 1160x1200 @2x settings window must pass all checks: {pass_2x:?}"
        );

        let wrong_dims = gradient_image(400, 500, 19);
        let dim_fail = evaluate_settings_window_checks(&wrong_dims, 580, 600, 1)?;
        assert!(
            dim_fail.iter().any(|c| c.name == "dimensions" && !c.passed),
            "mismatched dimensions must fail dimensions check: {dim_fail:?}"
        );
        Ok(())
    }

    #[test]
    fn manifest_serializes_to_valid_json_and_writes_atomically() -> Result<(), CoreError> {
        let manifest = SmokeManifest {
            width: 1440,
            height: 900,
            backing_scale: 2,
            total_elapsed_ms: 1_234,
            all_passed: true,
            shots: vec![SmokeShotReport {
                name: "01-default-expanded".into(),
                file: "01-default-expanded.png".into(),
                png_bytes: 42_000,
                pixel_width: 2880,
                pixel_height: 1800,
                elapsed_ms: 110,
                checks_passed: true,
                checks: vec![InvariantCheckResult {
                    name: "dimensions".into(),
                    passed: true,
                    detail: "2880x1800 (backing_scale=2)".into(),
                }],
            }],
        };

        let pretty = manifest.to_pretty_json_string();
        let parsed = parse_json(&pretty).map_err(|err| {
            CoreError::backend("test", format!("manifest JSON parse failed: {err}"))
        })?;
        assert_eq!(parsed.get("width").and_then(|v| v.as_u64()), Some(1440));
        assert_eq!(parsed.get("height").and_then(|v| v.as_u64()), Some(900));
        assert_eq!(
            parsed.get("backing_scale").and_then(|v| v.as_u64()),
            Some(2)
        );
        assert_eq!(
            parsed.get("all_passed").and_then(|v| v.as_bool()),
            Some(true)
        );
        let shots = parsed
            .get("shots")
            .and_then(|v| v.as_array())
            .ok_or_else(|| CoreError::backend("test", "missing shots array"))?;
        assert_eq!(shots.len(), 1);
        assert_eq!(
            shots[0].get("file").and_then(|v| v.as_str()),
            Some("01-default-expanded.png")
        );

        let dir =
            std::env::temp_dir().join(format!("owo-mux-smoke-checks-test-{}", std::process::id()));
        fs::create_dir_all(&dir)
            .map_err(|err| CoreError::backend("test", format!("create_dir_all failed: {err}")))?;
        let target = dir.join("manifest.json");
        let write_res = write_file_atomically(&target, pretty.as_bytes());
        let read_back = fs::read_to_string(&target);
        let _ = fs::remove_dir_all(&dir);
        write_res?;
        assert_eq!(
            read_back.map_err(|err| CoreError::backend("test", format!("read failed: {err}")))?,
            pretty
        );
        Ok(())
    }
}
