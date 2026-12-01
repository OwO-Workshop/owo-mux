use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use code_buddy_core::{
    BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyPose, BuddySpecies, CustomSpriteGrid,
    PETS_SHEET_FRAME_COUNT, ROBOT_SHEET_FRAME_COUNT, species_index,
};
use gpui::{Image, ImageFormat};

/// Logical display width and height of a Buddy pixel-art sprite in GPUI logical pixels.
pub const BUDDY_SPRITE_LOGICAL_PX: f32 = 32.0;
/// Integer nearest-neighbor pre-upscale factor turning 32x32 logical art into 64x64 Retina device pixels (1:1 at 2x scale).
pub const BUDDY_SPRITE_UPSCALE_FACTOR: u32 = 2;
/// Target Retina physical pixel dimension (`32 * 2 = 64` px) for nearest-neighbor sprite buffers.
const TARGET_RETINA_SPRITE_PX: u32 = BUDDY_SPRITE_GRID_SIZE as u32 * BUDDY_SPRITE_UPSCALE_FACTOR;
/// Maximum allowed output width or height after upscaling to bound memory usage.
pub const MAX_UPSCALED_SPRITE_DIM: u32 = 512;
/// Maximum number of cached custom sprite textures retained in `BuddySpriteAtlas`.
pub const MAX_CACHED_CUSTOM_SPRITES: usize = 64;
/// Solid purple backdrop color in `robot_spritesheet_full.png` keyed out to full transparency.
pub const ROBOT_BACKGROUND_KEY_RGBA: [u8; 4] = [118, 66, 138, 255];
/// Fully transparent RGBA pixel value used when keying out backdrop pixels.
const TRANSPARENT_RGBA: [u8; 4] = [0, 0, 0, 0];
/// Native 1:1 integer blit scale used for `LilCoach` and `misc_sprite_sheet.png` markers on the 32x32 canvas.
const NATIVE_BLIT_SCALE: usize = 1;

/// Number of bytes per RGBA pixel.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Maximum raw bytes carried by a single uncompressed DEFLATE stored block (RFC 1951).
const MAX_DEFLATE_STORED_BLOCK_LEN: usize = u16::MAX as usize;
/// Standard 8-byte PNG file signature (RFC 2083).
const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
/// Fixed byte length of a PNG IHDR chunk payload (width, height, bit depth, color type, compression, filter, interlace).
const PNG_IHDR_PAYLOAD_LEN: usize = 13;
/// Byte overhead for PNG headers and IHDR/IDAT/IEND framing when pre-sizing output vectors.
const PNG_FRAMING_OVERHEAD_BYTES: usize = 64;
/// PNG bit depth (8 bits per RGBA channel).
const PNG_BIT_DEPTH_8: u8 = 8;
/// PNG color type 6 (Truecolour with alpha — RGBA).
const PNG_COLOR_TYPE_RGBA: u8 = 6;
/// PNG compression method 0 (standard zlib/deflate).
const PNG_COMPRESSION_DEFLATE: u8 = 0;
/// PNG filter method 0 (adaptive 5-filter scheme).
const PNG_FILTER_METHOD_ADAPTIVE: u8 = 0;
/// PNG interlace method 0 (non-interlaced scanlines).
const PNG_INTERLACE_NONE: u8 = 0;
/// PNG scanline filter type 0 (None) prepended to each row.
const PNG_SCANLINE_FILTER_NONE: u8 = 0;
/// Zlib header bytes (`CMF=0x78` deflate/32K window, `FLG=0x01` valid FCHECK).
const ZLIB_HEADER_UNCOMPRESSED: [u8; 2] = [0x78, 0x01];
/// IEEE 802.3 reflected CRC-32 polynomial used by PNG chunks.
const CRC32_POLYNOMIAL: u32 = 0xEDB8_8320;
/// Prime modulus for zlib Adler-32 checksums (RFC 1950).
const ADLER32_MODULO: u32 = 65_521;
/// Total number of built-in animation slots across all species, poses, and frames.
const BUILTIN_SLOT_COUNT: usize =
    BuddySpecies::ALL.len() * BuddyPose::ALL.len() * BUDDY_ANIMATION_FRAME_COUNT;

/// Embedded Fitness Frenzy `pets.png` sprite sheet (`64x144`, 8x8 tiles, 8 animation frames per row).
const PETS_SHEET_PNG: &[u8] = include_bytes!("../assets/fitness-frenzy/pets.png");
/// Embedded Fitness Frenzy `robot_spritesheet_full.png` (`180x64`, 7 `IDLE` + 7 `RUN` frames on purple backdrop).
const ROBOT_SHEET_PNG: &[u8] =
    include_bytes!("../assets/fitness-frenzy/robot_spritesheet_full.png");
/// Embedded Fitness Frenzy `misc_sprite_sheet.png` (`16x80`, 16x16 tiles for `mark__!` and `mark__?`).
const MISC_SHEET_PNG: &[u8] = include_bytes!("../assets/fitness-frenzy/misc_sprite_sheet.png");

/// Source tile edge size in pixels for `pets.png`.
const PETS_TILE_SIZE: usize = 8;
/// Integer scale factor blitting 8x8 `pets.png` tiles cleanly to 24x24 inside the 32x32 logical canvas.
const PETS_BLIT_SCALE: usize = 3;
/// Horizontal origin centering 24x24 `pets.png` sprites inside the 32x32 logical canvas.
const PETS_BASE_X: i32 = 4;
/// Vertical origin bottom-aligning 24x24 `pets.png` sprites with 2 px foot clearance inside the 32x32 canvas.
const PETS_BASE_Y: i32 = 6;
/// Highest non-empty row index read from `pets.png` (`Diamond` trophy on row 12).
const PETS_MAX_ROW_INDEX: usize = 12;

/// Horizontal pixel start of frame 0 in `robot_spritesheet_full.png`.
const ROBOT_FIRST_FRAME_X: usize = 17;
/// Horizontal stride in pixels between consecutive frames in `robot_spritesheet_full.png`.
const ROBOT_FRAME_STRIDE_X: usize = 16;
/// Exact non-backdrop pixel width of each `LilCoach` frame.
const ROBOT_FRAME_WIDTH: usize = 12;
/// Exact non-backdrop pixel height spanning all `LilCoach` frames per animation row.
const ROBOT_FRAME_HEIGHT: usize = 19;
/// Top y-coordinate of the 7-frame `IDLE` row in `robot_spritesheet_full.png` (`y = 11..30`).
const ROBOT_IDLE_START_Y: usize = 11;
/// Top y-coordinate of the 7-frame `RUN` row in `robot_spritesheet_full.png` (`y = 35..54`).
const ROBOT_RUN_START_Y: usize = 35;
/// Horizontal origin centering 12x19 `LilCoach` sprites inside the 32x32 logical canvas.
const ROBOT_BASE_X: i32 = 10;
/// Vertical origin bottom-aligning 12x19 `LilCoach` sprites with 2 px foot clearance inside the 32x32 canvas.
const ROBOT_BASE_Y: i32 = 11;

/// Source rectangle inside an RGBA sprite sheet.
#[derive(Clone, Copy)]
struct SpriteRect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// Cropped bounding rectangle for yellow `mark__!` in `misc_sprite_sheet.png` tile `(0, 0)`.
const MARK_EXCLAMATION_RECT: SpriteRect = SpriteRect {
    x: 6,
    y: 2,
    width: 5,
    height: 13,
};
/// Cropped bounding rectangle for white `mark__?` in `misc_sprite_sheet.png` tile `(0, 1)`.
const MARK_QUESTION_RECT: SpriteRect = SpriteRect {
    x: 3,
    y: 19,
    width: 11,
    height: 11,
};
/// Top-right canvas x-origin for `mark__!` during `BuddyPose::Waving`.
const MARK_EXCLAMATION_DST_X: i32 = 26;
/// Top-right canvas x-origin for red-tinted `mark__?` during `BuddyPose::Alarmed`.
const MARK_QUESTION_DST_X: i32 = 20;

/// Vertical hop offsets per frame for 8-frame `pets.png` sprites in `BuddyPose::Waving`.
const PETS_WAVING_DY: [i32; PETS_SHEET_FRAME_COUNT] = [0, -3, -2, -1, 0, -3, -2, -1];
/// Vertical hop offsets per frame for 7-frame `LilCoach` in `BuddyPose::Waving` (wrap-continuous across 6 -> 0).
const ROBOT_WAVING_DY: [i32; ROBOT_SHEET_FRAME_COUNT] = [0, -2, -3, -3, -2, -1, -1];
/// Vertical bob y-origins for `mark__!` on 8-frame sheets.
const PETS_MARKER_Y: [i32; PETS_SHEET_FRAME_COUNT] = [1, 0, 1, 0, 1, 0, 1, 0];
/// Vertical bob y-origins for `mark__!` and `mark__?` on 7-frame `LilCoach` (wrap-continuous across 6 -> 0).
const ROBOT_MARKER_Y: [i32; ROBOT_SHEET_FRAME_COUNT] = [1, 0, 1, 0, 1, 2, 0];
/// Horizontal wiggle offsets per frame for 8-frame `pets.png` sprites in `BuddyPose::Alarmed`.
const PETS_ALARMED_DX: [i32; PETS_SHEET_FRAME_COUNT] = [-2, 2, -2, 2, -2, 2, -2, 2];
/// Vertical jitter offsets per frame for 8-frame `pets.png` sprites in `BuddyPose::Alarmed`.
const PETS_ALARMED_DY: [i32; PETS_SHEET_FRAME_COUNT] = [0, -1, 0, 0, 0, -1, 0, 0];
/// Horizontal wiggle offsets per frame for 7-frame `LilCoach` in `BuddyPose::Alarmed` (passes through 0 on frame 6).
const ROBOT_ALARMED_DX: [i32; ROBOT_SHEET_FRAME_COUNT] = [-2, 2, -2, 2, -2, 2, 0];
/// Vertical jitter offsets per frame for 7-frame `LilCoach` in `BuddyPose::Alarmed`.
const ROBOT_ALARMED_DY: [i32; ROBOT_SHEET_FRAME_COUNT] = [0, -1, 0, -1, 0, -1, 0];

/// RGB multiplier (`166 / 255 ≈ 65%`) dimming `BuddyPose::Snoozing` sprites so active Buddies stand out.
const SNOOZING_DIM_RGB: [u8; 3] = [166, 166, 166];
/// Alert-red RGB tint applied to white `mark__?` pixels while preserving its black pixel outline.
const ALARM_QUESTION_TINT_RGB: [u8; 3] = [248, 86, 86];
/// Rounding half-step for integer `/ 255` channel tint multiplication.
const CHANNEL_ROUND_BIAS: u16 = 127;
/// Maximum 8-bit channel value used as the divisor for channel tinting.
const CHANNEL_MAX: u16 = 255;

/// Raw RGBA pixel buffer produced by decoding, sprite compositing, or nearest-neighbor upscaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaSpriteBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Typed errors returned by PNG decoding, sprite compositing, upscaling, and PNG encoding helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpriteError {
    /// Width or height was zero or exceeded `MAX_UPSCALED_SPRITE_DIM`.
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

struct FitnessFrenzySheets {
    pets: RgbaSpriteBuffer,
    robot: RgbaSpriteBuffer,
    misc: RgbaSpriteBuffer,
}

static FITNESS_FRENZY_SHEETS: OnceLock<Result<FitnessFrenzySheets, SpriteError>> = OnceLock::new();

fn load_fitness_frenzy_sheets() -> Result<&'static FitnessFrenzySheets, SpriteError> {
    FITNESS_FRENZY_SHEETS
        .get_or_init(|| {
            let pets = decode_rgba_png(PETS_SHEET_PNG)?;
            let mut robot = decode_rgba_png(ROBOT_SHEET_PNG)?;
            let misc = decode_rgba_png(MISC_SHEET_PNG)?;

            validate_sheet_bounds(
                "pets.png",
                &pets,
                PETS_SHEET_FRAME_COUNT * PETS_TILE_SIZE,
                (PETS_MAX_ROW_INDEX + 1) * PETS_TILE_SIZE,
            )?;
            validate_sheet_bounds(
                "robot_spritesheet_full.png",
                &robot,
                ROBOT_FIRST_FRAME_X
                    + (ROBOT_SHEET_FRAME_COUNT - 1) * ROBOT_FRAME_STRIDE_X
                    + ROBOT_FRAME_WIDTH,
                (ROBOT_IDLE_START_Y + ROBOT_FRAME_HEIGHT)
                    .max(ROBOT_RUN_START_Y + ROBOT_FRAME_HEIGHT),
            )?;
            validate_sheet_bounds(
                "misc_sprite_sheet.png",
                &misc,
                (MARK_EXCLAMATION_RECT.x + MARK_EXCLAMATION_RECT.width)
                    .max(MARK_QUESTION_RECT.x + MARK_QUESTION_RECT.width),
                (MARK_EXCLAMATION_RECT.y + MARK_EXCLAMATION_RECT.height)
                    .max(MARK_QUESTION_RECT.y + MARK_QUESTION_RECT.height),
            )?;

            // Key out the solid purple backdrop in robot_spritesheet_full.png once on load.
            for pixel in robot.rgba.as_chunks_mut::<RGBA_BYTES_PER_PIXEL>().0 {
                if *pixel == ROBOT_BACKGROUND_KEY_RGBA {
                    *pixel = TRANSPARENT_RGBA;
                }
            }

            Ok(FitnessFrenzySheets { pets, robot, misc })
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn validate_sheet_bounds(
    name: &str,
    sheet: &RgbaSpriteBuffer,
    min_width: usize,
    min_height: usize,
) -> Result<(), SpriteError> {
    if (sheet.width as usize) < min_width || (sheet.height as usize) < min_height {
        return Err(SpriteError::PngDecode(format!(
            "{name} dimensions {}x{} are smaller than required {}x{}",
            sheet.width, sheet.height, min_width, min_height
        )));
    }
    Ok(())
}

/// Decodes a standard 8-bit RGBA PNG byte slice into a raw `RgbaSpriteBuffer`.
pub fn decode_rgba_png(png_bytes: &[u8]) -> Result<RgbaSpriteBuffer, SpriteError> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .map_err(|err| SpriteError::PngDecode(err.to_string()))?;

    // Validate output format and dimension caps before allocating decode memory (`PROG-064`).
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
        || header_width > MAX_UPSCALED_SPRITE_DIM
        || header_height > MAX_UPSCALED_SPRITE_DIM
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

/// Lazy, pre-upscaled GPUI image cache for built-in Fitness Frenzy Buddy sprites plus custom sprites.
pub struct BuddySpriteAtlas {
    builtin_frames: Vec<Option<Arc<Image>>>,
    warmed_poses: [[bool; BuddyPose::ALL.len()]; BuddySpecies::ALL.len()],
    custom_cache: HashMap<u64, Arc<Image>>,
    custom_order: VecDeque<u64>,
    evicted_custom_images: Vec<Arc<Image>>,
}

impl Default for BuddySpriteAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl BuddySpriteAtlas {
    /// Creates an empty sprite atlas that decodes and caches built-in frames lazily on demand.
    pub fn new() -> Self {
        Self {
            builtin_frames: vec![None; BUILTIN_SLOT_COUNT],
            warmed_poses: [[false; BuddyPose::ALL.len()]; BuddySpecies::ALL.len()],
            custom_cache: HashMap::new(),
            custom_order: VecDeque::new(),
            evicted_custom_images: Vec::new(),
        }
    }

    /// Returns the cached pre-upscaled GPUI image for a built-in species, pose, and animation frame.
    pub fn builtin_image(
        &mut self,
        species: BuddySpecies,
        pose: BuddyPose,
        frame_index: usize,
    ) -> Result<Arc<Image>, SpriteError> {
        let wrapped_frame = frame_index % species.frame_count();
        let slot = (species_index(species) * BuddyPose::ALL.len() + pose.index())
            * BUDDY_ANIMATION_FRAME_COUNT
            + wrapped_frame;

        if let Some(cached) = self.builtin_frames.get(slot).and_then(Option::as_ref) {
            return Ok(Arc::clone(cached));
        }

        let built = build_builtin_gpui_image(species, pose, wrapped_frame)?;
        if let Some(entry) = self.builtin_frames.get_mut(slot) {
            *entry = Some(Arc::clone(&built));
        }
        Ok(built)
    }

    /// Returns all animation frames for `(species, pose)` on the first call for that pair so callers
    /// can pre-warm GPUI's Metal atlas once without redundant per-render asset lookups.
    pub fn take_pose_frames_to_warm(
        &mut self,
        species: BuddySpecies,
        pose: BuddyPose,
    ) -> Result<Option<Vec<Arc<Image>>>, SpriteError> {
        let s_idx = species_index(species);
        let p_idx = pose.index();
        if self.warmed_poses[s_idx][p_idx] {
            return Ok(None);
        }

        let frame_count = species.frame_count();
        let mut frames = Vec::with_capacity(frame_count);
        for frame_index in 0..frame_count {
            frames.push(self.builtin_image(species, pose, frame_index)?);
        }
        self.warmed_poses[s_idx][p_idx] = true;
        Ok(Some(frames))
    }

    /// Returns a cached integer-upscaled GPUI image for a validated custom RGBA sprite grid.
    ///
    /// Note: power-of-two pixel-art dimensions (4, 8, 16, 32, 64) map to exact 1:1 Retina 64x64 pixels;
    /// arbitrary non-divisor sizes pick the largest integer factor fitting inside 64 px.
    pub fn custom_image(&mut self, grid: &CustomSpriteGrid) -> Result<Arc<Image>, SpriteError> {
        let content_hash = grid.content_hash();
        if let Some(cached) = self.custom_cache.get(&content_hash) {
            return Ok(Arc::clone(cached));
        }

        let max_side = grid.width().max(grid.height()).max(1);
        let integer_scale = (TARGET_RETINA_SPRITE_PX / max_side).max(1);
        let image =
            build_gpui_image_from_rgba(grid.rgba(), grid.width(), grid.height(), integer_scale)?;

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

    /// Drains any evicted custom sprite images so the GPUI view can release them from the asset cache.
    pub fn drain_evicted_custom_images(&mut self) -> Vec<Arc<Image>> {
        std::mem::take(&mut self.evicted_custom_images)
    }
}

/// Composes a built-in 32x32 Fitness Frenzy sprite and upscales it 2x nearest-neighbor to 64x64 Retina PNG.
fn build_builtin_gpui_image(
    species: BuddySpecies,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<Arc<Image>, SpriteError> {
    let base = render_buddy_base_sprite(species, pose, frame_index)?;
    let upscaled = upscale_nearest_rgba_unchecked(
        &base.rgba,
        BUDDY_SPRITE_GRID_SIZE,
        BUDDY_SPRITE_GRID_SIZE,
        BUDDY_SPRITE_UPSCALE_FACTOR as usize,
    );
    let png_bytes =
        encode_rgba_png_unchecked(&upscaled, TARGET_RETINA_SPRITE_PX, TARGET_RETINA_SPRITE_PX);
    Ok(Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)))
}

fn build_gpui_image_from_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    scale: u32,
) -> Result<Arc<Image>, SpriteError> {
    let upscaled = upscale_nearest_rgba(rgba, width, height, scale)?;
    let png_bytes = encode_rgba_png(&upscaled.rgba, upscaled.width, upscaled.height)?;
    Ok(Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)))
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
    let dst_rgba = upscale_nearest_rgba_unchecked(
        src_rgba,
        src_width as usize,
        src_height as usize,
        scale as usize,
    );

    Ok(RgbaSpriteBuffer {
        width: dst_width,
        height: dst_height,
        rgba: dst_rgba,
    })
}

fn upscale_nearest_rgba_unchecked(
    src_rgba: &[u8],
    src_w: usize,
    src_h: usize,
    scale: usize,
) -> Vec<u8> {
    let dst_w = src_w * scale;
    let dst_h = src_h * scale;
    let mut dst_rgba = vec![0u8; dst_w * dst_h * RGBA_BYTES_PER_PIXEL];

    for sy in 0..src_h {
        let src_row_offset = sy * src_w * RGBA_BYTES_PER_PIXEL;
        let dst_block_y = sy * scale;

        for sx in 0..src_w {
            let src_px_offset = src_row_offset + sx * RGBA_BYTES_PER_PIXEL;
            let pixel = &src_rgba[src_px_offset..src_px_offset + RGBA_BYTES_PER_PIXEL];
            let dst_block_x = sx * scale;

            for dy in 0..scale {
                let row_start = (dst_block_y + dy) * dst_w * RGBA_BYTES_PER_PIXEL;
                for dx in 0..scale {
                    let dst_px_offset = row_start + (dst_block_x + dx) * RGBA_BYTES_PER_PIXEL;
                    dst_rgba[dst_px_offset..dst_px_offset + RGBA_BYTES_PER_PIXEL]
                        .copy_from_slice(pixel);
                }
            }
        }
    }

    dst_rgba
}

/// Encodes an RGBA pixel buffer into a standard 8-bit RGBA PNG using uncompressed DEFLATE blocks.
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, SpriteError> {
    if width == 0
        || height == 0
        || width > MAX_UPSCALED_SPRITE_DIM
        || height > MAX_UPSCALED_SPRITE_DIM
    {
        return Err(SpriteError::InvalidDimensions { width, height });
    }
    let expected_len = checked_rgba_byte_len(width, height)?;
    if rgba.len() != expected_len {
        return Err(SpriteError::BufferLengthMismatch {
            expected: expected_len,
            actual: rgba.len(),
        });
    }

    Ok(encode_rgba_png_unchecked(rgba, width, height))
}

fn encode_rgba_png_unchecked(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let row_bytes = width as usize * RGBA_BYTES_PER_PIXEL;
    let raw_scanlines_len = height as usize * (row_bytes + 1);
    let mut scanlines = Vec::with_capacity(raw_scanlines_len);
    for row in rgba.chunks_exact(row_bytes) {
        scanlines.push(PNG_SCANLINE_FILTER_NONE);
        scanlines.extend_from_slice(row);
    }

    let zlib_payload = wrap_zlib_uncompressed(&scanlines);

    let mut ihdr = Vec::with_capacity(PNG_IHDR_PAYLOAD_LEN);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(PNG_BIT_DEPTH_8);
    ihdr.push(PNG_COLOR_TYPE_RGBA);
    ihdr.push(PNG_COMPRESSION_DEFLATE);
    ihdr.push(PNG_FILTER_METHOD_ADAPTIVE);
    ihdr.push(PNG_INTERLACE_NONE);

    let mut png =
        Vec::with_capacity(PNG_SIGNATURE.len() + PNG_FRAMING_OVERHEAD_BYTES + zlib_payload.len());
    png.extend_from_slice(&PNG_SIGNATURE);
    append_png_chunk(&mut png, *b"IHDR", &ihdr);
    append_png_chunk(&mut png, *b"IDAT", &zlib_payload);
    append_png_chunk(&mut png, *b"IEND", &[]);
    png
}

fn checked_rgba_byte_len(width: u32, height: u32) -> Result<usize, SpriteError> {
    let w = usize::try_from(width).map_err(|_| SpriteError::ArithmeticOverflow)?;
    let h = usize::try_from(height).map_err(|_| SpriteError::ArithmeticOverflow)?;
    w.checked_mul(h)
        .and_then(|pixels| pixels.checked_mul(RGBA_BYTES_PER_PIXEL))
        .ok_or(SpriteError::ArithmeticOverflow)
}

fn wrap_zlib_uncompressed(data: &[u8]) -> Vec<u8> {
    let block_count = data.len().div_ceil(MAX_DEFLATE_STORED_BLOCK_LEN).max(1);
    let mut out = Vec::with_capacity(2 + data.len() + block_count * 5 + 4);
    out.extend_from_slice(&ZLIB_HEADER_UNCOMPRESSED);

    if data.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        let mut chunks = data.chunks(MAX_DEFLATE_STORED_BLOCK_LEN).peekable();
        while let Some(chunk) = chunks.next() {
            let is_final = chunks.peek().is_none();
            // Chunk length is bounded by MAX_DEFLATE_STORED_BLOCK_LEN == u16::MAX.
            let block_len = u16::try_from(chunk.len()).unwrap_or(u16::MAX);
            out.push(u8::from(is_final));
            out.extend_from_slice(&block_len.to_le_bytes());
            out.extend_from_slice(&(!block_len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }

    let adler = adler32(data);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn append_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    // Validated sprite PNG chunks (<= 512x512 RGBA ~ 1 MiB) always fit comfortably inside u32::MAX.
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_png(&chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &byte in bytes {
        s1 = (s1 + u32::from(byte)) % ADLER32_MODULO;
        s2 = (s2 + s1) % ADLER32_MODULO;
    }
    (s2 << 16) | s1
}

fn crc32_png(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (CRC32_POLYNOMIAL & mask);
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// Fitness Frenzy Sprite Sheet Compositor (32x32 logical canvas -> 64x64 Retina)
// ---------------------------------------------------------------------------

struct PixelCanvas {
    rgba: Vec<u8>,
}

impl PixelCanvas {
    fn new() -> Self {
        Self {
            rgba: vec![0u8; BUDDY_SPRITE_GRID_SIZE * BUDDY_SPRITE_GRID_SIZE * RGBA_BYTES_PER_PIXEL],
        }
    }

    fn set(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if x < 0
            || y < 0
            || x >= BUDDY_SPRITE_GRID_SIZE as i32
            || y >= BUDDY_SPRITE_GRID_SIZE as i32
        {
            return;
        }
        let offset = (y as usize * BUDDY_SPRITE_GRID_SIZE + x as usize) * RGBA_BYTES_PER_PIXEL;
        self.rgba[offset..offset + RGBA_BYTES_PER_PIXEL].copy_from_slice(&color);
    }

    fn blit_region(
        &mut self,
        sheet: &RgbaSpriteBuffer,
        src: SpriteRect,
        dst: (i32, i32),
        scale: usize,
        rgb_tint: Option<[u8; 3]>,
    ) {
        let sheet_w = sheet.width as usize;
        let sheet_h = sheet.height as usize;
        // Sheet bounds are validated once in load_fitness_frenzy_sheets (`PROG-068`).
        assert!(src.x + src.width <= sheet_w && src.y + src.height <= sheet_h);

        let (dst_x, dst_y) = dst;
        for sy in 0..src.height {
            let row_base = (src.y + sy) * sheet_w;
            for sx in 0..src.width {
                let px_off = (row_base + src.x + sx) * RGBA_BYTES_PER_PIXEL;
                let Some(src_px) = sheet.rgba.get(px_off..px_off + RGBA_BYTES_PER_PIXEL) else {
                    continue;
                };
                if src_px[3] == 0 {
                    continue;
                }
                let color = match rgb_tint {
                    Some(tint) => [
                        mul_channel(src_px[0], tint[0]),
                        mul_channel(src_px[1], tint[1]),
                        mul_channel(src_px[2], tint[2]),
                        src_px[3],
                    ],
                    None => [src_px[0], src_px[1], src_px[2], src_px[3]],
                };

                let block_x = dst_x + (sx * scale) as i32;
                let block_y = dst_y + (sy * scale) as i32;
                for dy in 0..scale {
                    for dx in 0..scale {
                        self.set(block_x + dx as i32, block_y + dy as i32, color);
                    }
                }
            }
        }
    }

    fn into_buffer(self) -> RgbaSpriteBuffer {
        RgbaSpriteBuffer {
            width: BUDDY_SPRITE_GRID_SIZE as u32,
            height: BUDDY_SPRITE_GRID_SIZE as u32,
            rgba: self.rgba,
        }
    }
}

const fn mul_channel(channel: u8, factor: u8) -> u8 {
    ((channel as u16 * factor as u16 + CHANNEL_ROUND_BIAS) / CHANNEL_MAX) as u8
}

/// Maps a `pets.png` species to its 1-based row index (matching Fitness Frenzy `avatar.dart`).
const fn pets_sheet_row(species: BuddySpecies) -> Option<usize> {
    match species {
        BuddySpecies::Crypto => Some(1),
        BuddySpecies::MrMelts => Some(2),
        BuddySpecies::Mumbo => Some(3),
        BuddySpecies::Jumper => Some(4),
        BuddySpecies::Shiney => Some(5),
        BuddySpecies::Cake => Some(6),
        BuddySpecies::MiniCoach => Some(7),
        BuddySpecies::Caky3 => Some(8),
        BuddySpecies::Bronze => Some(9),
        BuddySpecies::Silver => Some(10),
        BuddySpecies::Gold => Some(11),
        BuddySpecies::Diamond => Some(12),
        BuddySpecies::LilCoach => None,
    }
}

/// Renders a 32x32 RGBA Buddy frame directly from Christian's embedded Fitness Frenzy sprite sheets.
pub fn render_buddy_base_sprite(
    species: BuddySpecies,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<RgbaSpriteBuffer, SpriteError> {
    let sheets = load_fitness_frenzy_sheets()?;
    let frame = frame_index % species.frame_count();
    let is_robot = species == BuddySpecies::LilCoach;
    let mut canvas = PixelCanvas::new();

    let (dx, dy) = match pose {
        BuddyPose::Typing | BuddyPose::Snoozing => (0, 0),
        BuddyPose::Waving => {
            let hop_y = if is_robot {
                ROBOT_WAVING_DY[frame]
            } else {
                PETS_WAVING_DY[frame]
            };
            (0, hop_y)
        }
        BuddyPose::Alarmed => {
            if is_robot {
                (ROBOT_ALARMED_DX[frame], ROBOT_ALARMED_DY[frame])
            } else {
                (PETS_ALARMED_DX[frame], PETS_ALARMED_DY[frame])
            }
        }
    };

    let pet_tint = if pose == BuddyPose::Snoozing {
        Some(SNOOZING_DIM_RGB)
    } else {
        None
    };

    match pets_sheet_row(species) {
        Some(row_index) => {
            let src = SpriteRect {
                x: frame * PETS_TILE_SIZE,
                y: row_index * PETS_TILE_SIZE,
                width: PETS_TILE_SIZE,
                height: PETS_TILE_SIZE,
            };
            canvas.blit_region(
                &sheets.pets,
                src,
                (PETS_BASE_X + dx, PETS_BASE_Y + dy),
                PETS_BLIT_SCALE,
                pet_tint,
            );
        }
        None => {
            let row_start_y = if pose == BuddyPose::Snoozing {
                ROBOT_IDLE_START_Y
            } else {
                ROBOT_RUN_START_Y
            };
            let src = SpriteRect {
                x: ROBOT_FIRST_FRAME_X + frame * ROBOT_FRAME_STRIDE_X,
                y: row_start_y,
                width: ROBOT_FRAME_WIDTH,
                height: ROBOT_FRAME_HEIGHT,
            };
            canvas.blit_region(
                &sheets.robot,
                src,
                (ROBOT_BASE_X + dx, ROBOT_BASE_Y + dy),
                NATIVE_BLIT_SCALE,
                pet_tint,
            );
        }
    }

    let marker_y = if is_robot {
        ROBOT_MARKER_Y[frame]
    } else {
        PETS_MARKER_Y[frame]
    };

    match pose {
        BuddyPose::Waving => {
            canvas.blit_region(
                &sheets.misc,
                MARK_EXCLAMATION_RECT,
                (MARK_EXCLAMATION_DST_X, marker_y),
                NATIVE_BLIT_SCALE,
                None,
            );
        }
        BuddyPose::Alarmed => {
            canvas.blit_region(
                &sheets.misc,
                MARK_QUESTION_RECT,
                (MARK_QUESTION_DST_X, marker_y),
                NATIVE_BLIT_SCALE,
                Some(ALARM_QUESTION_TINT_RGB),
            );
        }
        BuddyPose::Typing | BuddyPose::Snoozing => {}
    }

    Ok(canvas.into_buffer())
}
