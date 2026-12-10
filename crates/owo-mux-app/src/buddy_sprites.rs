use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::Cursor;
use std::sync::Arc;

use gpui::RenderImage;
use image::{Frame, RgbaImage};
use owo_mux_core::{
    AGENT_BUDDY_FRAME_COUNT, BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyIconId,
    BuddyPose, BuddySpecies, CustomSpriteGrid, MAX_PACK_STRIP_DIM, STANDARD_BUDDY_FRAME_COUNT,
    ThemeColors,
};

use crate::agent_sprites::{AGENT_SPRITE_PIXEL_DIM, render_agent_buddy_bgra};
use crate::standard_pack::{
    STANDARD_SPRITE_PIXEL_DIM, render_standard_buddy_rgba, render_standard_buddy_themed_bgra,
};

const _: () = assert!(
    STANDARD_BUDDY_FRAME_COUNT > 0
        && STANDARD_BUDDY_FRAME_COUNT <= BUDDY_ANIMATION_FRAME_COUNT
        && AGENT_BUDDY_FRAME_COUNT > 0
        && AGENT_BUDDY_FRAME_COUNT <= BUDDY_ANIMATION_FRAME_COUNT
);

/// Logical display width and height of a Vector Buddy sprite in GPUI logical pixels (`24x24px` crisp HiDPI).
pub const BUDDY_SPRITE_LOGICAL_PX: f32 = 24.0;
/// Integer nearest-neighbor upscale factor turning 16x16 logical pixel art into 64x64 Retina device pixels (1:1 at 2x scale).
pub const BUDDY_SPRITE_UPSCALE_FACTOR: u32 = 4;
/// Target Retina physical pixel dimension (`16 * 4 = 64` px) for nearest-neighbor sprite buffers.
const TARGET_RETINA_SPRITE_PX: u32 = BUDDY_SPRITE_GRID_SIZE as u32 * BUDDY_SPRITE_UPSCALE_FACTOR;
/// Maximum allowed output width or height after upscaling to bound memory usage.
pub const MAX_UPSCALED_SPRITE_DIM: u32 = 512;
/// Maximum number of cached custom sprite textures retained in `BuddySpriteAtlas`.
pub const MAX_CACHED_CUSTOM_SPRITES: usize = 192;

/// Number of bytes per RGBA/BGRA pixel.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Total number of built-in animation slots across all registered Icon Packs, poses, and frames.
const BUILTIN_SLOT_COUNT: usize =
    BuddyIconId::TOTAL_COUNT * BuddyPose::ALL.len() * BUDDY_ANIMATION_FRAME_COUNT;

/// Raw RGBA pixel buffer produced by decoding, sprite slicing, or nearest-neighbor upscaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaSpriteBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Typed errors returned by PNG decoding, sprite slicing, upscaling, and BGRA8 `RenderImage` construction helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpriteError {
    /// Width or height was zero or exceeded the allowed dimension cap.
    InvalidDimensions { width: u32, height: u32 },
    /// Integer upscale factor must be strictly positive.
    InvalidScale(u32),
    /// Provided RGBA slice length did not equal `width * height * 4`.
    BufferLengthMismatch { expected: usize, actual: usize },
    /// Checked byte-size or pixel-count arithmetic overflowed.
    ArithmeticOverflow,
    /// Embedded or supplied PNG bytes could not be decoded as 8-bit RGBA.
    PngDecode(String),
}

impl fmt::Display for SpriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => write!(
                f,
                "invalid sprite dimensions {width}x{height} (must be 1..={MAX_UPSCALED_SPRITE_DIM})"
            ),
            Self::InvalidScale(scale) => {
                write!(f, "invalid nearest-neighbor upscale factor {scale}")
            }
            Self::BufferLengthMismatch { expected, actual } => write!(
                f,
                "sprite RGBA buffer length {actual} does not match expected {expected}"
            ),
            Self::ArithmeticOverflow => write!(f, "sprite buffer size arithmetic overflow"),
            Self::PngDecode(reason) => write!(f, "failed to decode RGBA PNG: {reason}"),
        }
    }
}

impl std::error::Error for SpriteError {}

/// Decodes a standard 8-bit RGBA PNG byte slice enforcing `MAX_UPSCALED_SPRITE_DIM` bounds.
pub fn decode_rgba_png(png_bytes: &[u8]) -> Result<RgbaSpriteBuffer, SpriteError> {
    decode_rgba_png_with_limits(png_bytes, MAX_UPSCALED_SPRITE_DIM, MAX_UPSCALED_SPRITE_DIM)
}

/// Decodes a local Buddy pack strip PNG enforcing `MAX_PACK_STRIP_DIM` bounds for `LocalBuddyPackAsset::to_pack` (`RULE-027`).
pub fn decode_pack_strip_png(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let buf = decode_rgba_png_with_limits(png_bytes, MAX_PACK_STRIP_DIM, MAX_PACK_STRIP_DIM)
        .map_err(|err| err.to_string())?;
    Ok((buf.width, buf.height, buf.rgba))
}

/// Decodes a standard 8-bit RGBA PNG byte slice enforcing explicit `max_width x max_height` bounds (`PROG-064`).
pub(crate) fn decode_rgba_png_with_limits(
    png_bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<RgbaSpriteBuffer, SpriteError> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .map_err(|err| SpriteError::PngDecode(err.to_string()))?;

    let (out_color, out_depth) = reader.output_color_type();
    if out_color != png::ColorType::Rgba || out_depth != png::BitDepth::Eight {
        return Err(SpriteError::PngDecode(format!(
            "expected 8-bit RGBA PNG, got {out_color:?}/{out_depth:?}"
        )));
    }
    let header_width = reader.info().width;
    let header_height = reader.info().height;
    if header_width == 0
        || header_height == 0
        || header_width > max_width
        || header_height > max_height
    {
        return Err(SpriteError::InvalidDimensions {
            width: header_width,
            height: header_height,
        });
    }

    let expected_len = checked_rgba_byte_len(header_width, header_height)?;
    let output_len = reader
        .output_buffer_size()
        .ok_or(SpriteError::ArithmeticOverflow)?;
    let mut rgba = vec![0u8; output_len];
    let info = reader
        .next_frame(&mut rgba)
        .map_err(|err| SpriteError::PngDecode(err.to_string()))?;

    rgba.truncate(info.buffer_size());
    if rgba.len() != expected_len {
        return Err(SpriteError::BufferLengthMismatch {
            expected: expected_len,
            actual: rgba.len(),
        });
    }

    Ok(RgbaSpriteBuffer {
        width: info.width,
        height: info.height,
        rgba,
    })
}

/// Lazy, pre-upscaled GPUI `RenderImage` cache for all registered Buddy Icon Packs plus custom sprites.
pub struct BuddySpriteAtlas {
    /// Active theme palette driving `#4 Anodized Duo-Tone` semantic color slots for built-in Vector Buddies.
    active_theme: ThemeColors,
    /// Flat O(1) cache indexed by `(icon.dense_index() * pose_count + pose.index()) * frame_stride + frame`.
    builtin_frames: Vec<Option<Arc<RenderImage>>>,
    /// Per-`(icon, pose)` flags tracking whether all animation frames have already been warmed.
    warmed_poses: [[bool; BuddyPose::ALL.len()]; BuddyIconId::TOTAL_COUNT],
    /// LRU cache of integer-upscaled custom RGBA sprites keyed by `CustomSpriteGrid::content_hash()`.
    custom_cache: HashMap<u64, Arc<RenderImage>>,
    /// Recency queue ordering keys in `custom_cache` from least- to most-recently used.
    custom_order: VecDeque<u64>,
    /// Evicted sprite textures held until no active GPUI render tree still retains a clone.
    evicted_custom_images: Vec<Arc<RenderImage>>,
}

impl Default for BuddySpriteAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl BuddySpriteAtlas {
    /// Creates an empty sprite atlas that builds and caches built-in BGRA8 `RenderImage` frames lazily on demand.
    pub fn new() -> Self {
        Self {
            active_theme: ThemeColors::default(),
            builtin_frames: vec![None; BUILTIN_SLOT_COUNT],
            warmed_poses: [[false; BuddyPose::ALL.len()]; BuddyIconId::TOTAL_COUNT],
            custom_cache: HashMap::new(),
            custom_order: VecDeque::new(),
            evicted_custom_images: Vec::new(),
        }
    }

    /// Returns the active `ThemeColors` currently harmonizing built-in Vector Buddy sprites.
    pub const fn active_theme(&self) -> ThemeColors {
        self.active_theme
    }

    /// Updates the active theme palette and retires cached built-in Vector Buddy frames so all 16 Buddies re-harmonize live.
    pub fn set_theme(&mut self, colors: ThemeColors) -> bool {
        if self.active_theme == colors {
            return false;
        }
        self.active_theme = colors;
        for slot in &mut self.builtin_frames {
            if let Some(previous) = slot.take() {
                self.evicted_custom_images.push(previous);
            }
        }
        self.warmed_poses = [[false; BuddyPose::ALL.len()]; BuddyIconId::TOTAL_COUNT];
        true
    }

    /// Returns the cached 64x64 Retina BGRA8 GPUI `RenderImage` for any registered `BuddyIconId`, pose, and frame.
    pub fn icon_image(
        &mut self,
        icon: BuddyIconId,
        pose: BuddyPose,
        frame_index: usize,
    ) -> Result<Arc<RenderImage>, SpriteError> {
        let wrapped_frame = frame_index % icon.frame_count();
        let slot = (icon.dense_index() * BuddyPose::ALL.len() + pose.index())
            * BUDDY_ANIMATION_FRAME_COUNT
            + wrapped_frame;

        if let Some(cached) = self.builtin_frames.get(slot).and_then(Option::as_ref) {
            return Ok(Arc::clone(cached));
        }

        let built = build_icon_render_image(icon, pose, wrapped_frame, &self.active_theme)?;
        if let Some(entry) = self.builtin_frames.get_mut(slot) {
            *entry = Some(Arc::clone(&built));
        }
        Ok(built)
    }

    /// Returns the cached 64x64 Retina BGRA8 GPUI `RenderImage` for an `OwOStandard` character, pose, and frame.
    pub fn builtin_image(
        &mut self,
        species: BuddySpecies,
        pose: BuddyPose,
        frame_index: usize,
    ) -> Result<Arc<RenderImage>, SpriteError> {
        self.icon_image(BuddyIconId::OwOStandard(species), pose, frame_index)
    }

    /// Returns all animation frames for `(icon, pose)` on the first call for that pair so callers
    /// can eagerly populate the atlas once without redundant per-render lookups.
    pub fn take_icon_pose_frames_to_warm(
        &mut self,
        icon: BuddyIconId,
        pose: BuddyPose,
    ) -> Result<Option<Vec<Arc<RenderImage>>>, SpriteError> {
        let i_idx = icon.dense_index();
        let p_idx = pose.index();
        if self.warmed_poses[i_idx][p_idx] {
            return Ok(None);
        }

        let frame_count = icon.frame_count();
        let mut frames = Vec::with_capacity(frame_count);
        for frame_index in 0..frame_count {
            frames.push(self.icon_image(icon, pose, frame_index)?);
        }
        self.warmed_poses[i_idx][p_idx] = true;
        Ok(Some(frames))
    }

    /// Returns all animation frames for an `OwOStandard` `(species, pose)` on first call.
    pub fn take_pose_frames_to_warm(
        &mut self,
        species: BuddySpecies,
        pose: BuddyPose,
    ) -> Result<Option<Vec<Arc<RenderImage>>>, SpriteError> {
        self.take_icon_pose_frames_to_warm(BuddyIconId::OwOStandard(species), pose)
    }

    /// Returns a cached integer-upscaled BGRA8 GPUI `RenderImage` for a validated custom RGBA sprite grid.
    ///
    /// Uses LRU eviction capped at `MAX_CACHED_CUSTOM_SPRITES`; evicted entries are held until
    /// `drain_droppable_custom_images` observes `Arc::strong_count == 1` so in-flight GPUI paints
    /// cannot re-upload a dropped `ImageId`.
    ///
    /// Note: power-of-two pixel-art dimensions (4, 8, 16, 32, 64) map to exact 1:1 Retina 64x64 pixels;
    /// arbitrary non-divisor sizes pick the largest integer factor fitting inside 64 px.
    pub fn custom_image(
        &mut self,
        grid: &CustomSpriteGrid,
    ) -> Result<Arc<RenderImage>, SpriteError> {
        let content_hash = grid.content_hash();
        if let Some(cached) = self.custom_cache.get(&content_hash) {
            let image = Arc::clone(cached);
            if let Some(pos) = self.custom_order.iter().position(|h| *h == content_hash) {
                self.custom_order.remove(pos);
            }
            self.custom_order.push_back(content_hash);
            return Ok(image);
        }

        let max_side = grid.width().max(grid.height()).max(1);
        let integer_scale = (TARGET_RETINA_SPRITE_PX / max_side).max(1);
        let image =
            build_render_image_from_rgba(grid.rgba(), grid.width(), grid.height(), integer_scale)?;

        while self.custom_cache.len() >= MAX_CACHED_CUSTOM_SPRITES {
            if let Some(oldest_hash) = self.custom_order.pop_front() {
                if let Some(evicted) = self.custom_cache.remove(&oldest_hash) {
                    self.evicted_custom_images.push(evicted);
                }
            } else {
                break;
            }
        }
        self.custom_order.push_back(content_hash);
        self.custom_cache.insert(content_hash, Arc::clone(&image));
        Ok(image)
    }

    /// Drains evicted custom sprite `RenderImage`s that have no remaining external holders (`Arc::strong_count == 1`).
    ///
    /// Deferring drops while a render tree still holds a clone guarantees `cx.drop_image` never races
    /// ahead of GPUI's `paint()` phase and leaks a Metal atlas tile.
    pub fn drain_droppable_custom_images(&mut self) -> Vec<Arc<RenderImage>> {
        let mut droppable = Vec::new();
        let mut still_in_use = Vec::new();
        for image in self.evicted_custom_images.drain(..) {
            if Arc::strong_count(&image) == 1 {
                droppable.push(image);
            } else {
                still_in_use.push(image);
            }
        }
        self.evicted_custom_images = still_in_use;
        droppable
    }
}

/// Renders a 64x64 Retina BGRA8 `RenderImage` for any registered `BuddyIconId` pack variant harmonized to `colors`.
fn build_icon_render_image(
    icon: BuddyIconId,
    pose: BuddyPose,
    frame_index: usize,
    colors: &ThemeColors,
) -> Result<Arc<RenderImage>, SpriteError> {
    match icon {
        BuddyIconId::OwOStandard(buddy) => {
            let bgra = render_standard_buddy_themed_bgra(buddy, pose, frame_index, colors)?;
            wrap_bgra_render_image(STANDARD_SPRITE_PIXEL_DIM, STANDARD_SPRITE_PIXEL_DIM, bgra)
        }
        BuddyIconId::Agent(kind) => {
            let bgra = render_agent_buddy_bgra(kind, pose, frame_index);
            wrap_bgra_render_image(AGENT_SPRITE_PIXEL_DIM, AGENT_SPRITE_PIXEL_DIM, bgra)
        }
    }
}

/// Renders a 64x64 Retina RGBA frame for an `OwOStandard` Buddy character directly from `owo-buddies-sheet.png`.
pub fn render_buddy_base_sprite(
    species: BuddySpecies,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<RgbaSpriteBuffer, SpriteError> {
    render_standard_buddy_rgba(species, pose, frame_index)
}

/// Validates, nearest-neighbor upscales, and R↔B swizzles an RGBA buffer directly into a GPUI BGRA8 `RenderImage`.
pub fn build_render_image_from_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    scale: u32,
) -> Result<Arc<RenderImage>, SpriteError> {
    let (dst_width, dst_height) = validate_upscale_inputs(rgba, width, height, scale)?;
    let bgra = upscale_nearest_impl(rgba, width as usize, height as usize, scale as usize, true);
    wrap_bgra_render_image(dst_width, dst_height, bgra)
}

/// Wraps a validated BGRA8 byte buffer into a single-frame GPUI `RenderImage` without PNG encoding or async decode.
fn wrap_bgra_render_image(
    width: u32,
    height: u32,
    bgra: Vec<u8>,
) -> Result<Arc<RenderImage>, SpriteError> {
    let expected = checked_rgba_byte_len(width, height)?;
    let actual = bgra.len();
    let buffer = RgbaImage::from_raw(width, height, bgra)
        .ok_or(SpriteError::BufferLengthMismatch { expected, actual })?;
    Ok(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

/// Validates source dimensions, byte length, scale factor, and output dimension caps (`PROG-064`).
fn validate_upscale_inputs(
    src_rgba: &[u8],
    src_width: u32,
    src_height: u32,
    scale: u32,
) -> Result<(u32, u32), SpriteError> {
    if scale == 0 {
        return Err(SpriteError::InvalidScale(scale));
    }
    if src_width == 0 || src_height == 0 {
        return Err(SpriteError::InvalidDimensions {
            width: src_width,
            height: src_height,
        });
    }

    let expected_src_len = checked_rgba_byte_len(src_width, src_height)?;
    if src_rgba.len() != expected_src_len {
        return Err(SpriteError::BufferLengthMismatch {
            expected: expected_src_len,
            actual: src_rgba.len(),
        });
    }

    let dst_width = src_width
        .checked_mul(scale)
        .ok_or(SpriteError::ArithmeticOverflow)?;
    let dst_height = src_height
        .checked_mul(scale)
        .ok_or(SpriteError::ArithmeticOverflow)?;
    if dst_width > MAX_UPSCALED_SPRITE_DIM || dst_height > MAX_UPSCALED_SPRITE_DIM {
        return Err(SpriteError::InvalidDimensions {
            width: dst_width,
            height: dst_height,
        });
    }

    let _dst_len = checked_rgba_byte_len(dst_width, dst_height)?;
    Ok((dst_width, dst_height))
}

/// Upsamples an RGBA pixel buffer by an exact integer factor using nearest-neighbor replication.
///
/// Pre-upscaling pixel art to exact Retina physical pixels keeps edges razor-sharp on GPUI's
/// bilinear Metal atlas sampler without needing a custom shader fork.
pub fn upscale_nearest_rgba(
    src_rgba: &[u8],
    src_width: u32,
    src_height: u32,
    scale: u32,
) -> Result<RgbaSpriteBuffer, SpriteError> {
    let (dst_width, dst_height) = validate_upscale_inputs(src_rgba, src_width, src_height, scale)?;
    let dst_rgba = upscale_nearest_impl(
        src_rgba,
        src_width as usize,
        src_height as usize,
        scale as usize,
        false,
    );

    Ok(RgbaSpriteBuffer {
        width: dst_width,
        height: dst_height,
        rgba: dst_rgba,
    })
}

/// Returns one pixel with optional R↔B channel swizzle for BGRA8 GPU upload.
#[inline]
const fn pack_pixel_bytes(src_px: [u8; 4], swap_rb: bool) -> [u8; 4] {
    if swap_rb {
        [src_px[2], src_px[1], src_px[0], src_px[3]]
    } else {
        src_px
    }
}

/// Upscales `src_rgba` (`src_w x src_h`) by integer `scale` using nearest-neighbor row duplication, optionally swizzling R↔B into BGRA8.
fn upscale_nearest_impl(
    src_rgba: &[u8],
    src_w: usize,
    src_h: usize,
    scale: usize,
    swap_rb: bool,
) -> Vec<u8> {
    let dst_w = src_w * scale;
    let dst_h = src_h * scale;
    let dst_row_bytes = dst_w * RGBA_BYTES_PER_PIXEL;
    let mut dst = vec![0u8; dst_row_bytes * dst_h];
    let src_pixels = src_rgba.as_chunks::<RGBA_BYTES_PER_PIXEL>().0;

    for sy in 0..src_h {
        let src_row = &src_pixels[sy * src_w..(sy + 1) * src_w];
        let first_dst_row_start = sy * scale * dst_row_bytes;
        {
            let first_row_pixels = dst[first_dst_row_start..first_dst_row_start + dst_row_bytes]
                .as_chunks_mut::<RGBA_BYTES_PER_PIXEL>()
                .0;
            if scale == 1 {
                for (dst_px, src_px) in first_row_pixels.iter_mut().zip(src_row.iter()) {
                    *dst_px = pack_pixel_bytes(*src_px, swap_rb);
                }
            } else {
                for (sx, src_px) in src_row.iter().enumerate() {
                    let packed = pack_pixel_bytes(*src_px, swap_rb);
                    first_row_pixels[sx * scale..(sx + 1) * scale].fill(packed);
                }
            }
        }
        for dy in 1..scale {
            let target_start = first_dst_row_start + dy * dst_row_bytes;
            dst.copy_within(
                first_dst_row_start..first_dst_row_start + dst_row_bytes,
                target_start,
            );
        }
    }

    dst
}

/// Computes checked `width * height * 4` RGBA byte length, returning `SpriteError::ArithmeticOverflow` on overflow.
fn checked_rgba_byte_len(width: u32, height: u32) -> Result<usize, SpriteError> {
    let w = usize::try_from(width).map_err(|_| SpriteError::ArithmeticOverflow)?;
    let h = usize::try_from(height).map_err(|_| SpriteError::ArithmeticOverflow)?;
    w.checked_mul(h)
        .and_then(|pixels| pixels.checked_mul(RGBA_BYTES_PER_PIXEL))
        .ok_or(SpriteError::ArithmeticOverflow)
}
