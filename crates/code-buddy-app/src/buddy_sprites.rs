use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use code_buddy_core::{
    AGENT_BUDDY_FRAME_COUNT, BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyIconId,
    BuddyPose, BuddySpecies, CustomSpriteGrid, PETS_SHEET_FRAME_COUNT, ROBOT_SHEET_FRAME_COUNT,
    STANDARD_BUDDY_FRAME_COUNT,
};
use gpui::RenderImage;
use image::{Frame, RgbaImage};

use crate::agent_sprites::{AGENT_SPRITE_PIXEL_DIM, render_agent_buddy_bgra};
use crate::standard_pack::{STANDARD_SPRITE_PIXEL_DIM, render_standard_buddy_bgra};

const _: () = assert!(
    STANDARD_BUDDY_FRAME_COUNT > 0
        && STANDARD_BUDDY_FRAME_COUNT <= BUDDY_ANIMATION_FRAME_COUNT
        && AGENT_BUDDY_FRAME_COUNT > 0
        && AGENT_BUDDY_FRAME_COUNT <= BUDDY_ANIMATION_FRAME_COUNT
);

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

/// Number of bytes per RGBA/BGRA pixel.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Total number of built-in animation slots across all registered Icon Packs, poses, and frames.
const BUILTIN_SLOT_COUNT: usize =
    BuddyIconId::TOTAL_COUNT * BuddyPose::ALL.len() * BUDDY_ANIMATION_FRAME_COUNT;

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

/// Typed errors returned by PNG decoding, sprite compositing, upscaling, and BGRA8 `RenderImage` construction helpers.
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

/// Decoded built-in Fitness Frenzy PNG sprite sheets cached once per process.
struct FitnessFrenzySheets {
    /// Decoded `pets.png` sprite sheet holding 8-frame animations for 12 pet species.
    pets: RgbaSpriteBuffer,
    /// Decoded `robot_spritesheet_full.png` with purple backdrop keyed to transparent.
    robot: RgbaSpriteBuffer,
    /// Decoded `misc_sprite_sheet.png` holding exclamation and question pose overlays.
    misc: RgbaSpriteBuffer,
}

static FITNESS_FRENZY_SHEETS: OnceLock<Result<FitnessFrenzySheets, SpriteError>> = OnceLock::new();

/// Lazily decodes, validates, and caches the embedded Fitness Frenzy sprite sheets once per process.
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

/// Verifies decoded sprite sheet `sheet` meets at least `min_width x min_height`, returning `SpriteError::PngDecode` otherwise.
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

/// Lazy, pre-upscaled GPUI `RenderImage` cache for all registered Buddy Icon Packs plus custom sprites.
pub struct BuddySpriteAtlas {
    /// Flat O(1) cache indexed by `(icon.dense_index() * pose_count + pose.index()) * frame_stride + frame`.
    builtin_frames: Vec<Option<Arc<RenderImage>>>,
    /// Per-`(icon, pose)` flags tracking whether all animation frames have already been warmed.
    warmed_poses: [[bool; BuddyPose::ALL.len()]; BuddyIconId::TOTAL_COUNT],
    /// LRU cache of integer-upscaled custom RGBA sprites keyed by `CustomSpriteGrid::content_hash()`.
    custom_cache: HashMap<u64, Arc<RenderImage>>,
    /// Recency queue ordering keys in `custom_cache` from least- to most-recently used.
    custom_order: VecDeque<u64>,
    /// Evicted custom sprite textures held until no active GPUI render tree still retains a clone.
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
            builtin_frames: vec![None; BUILTIN_SLOT_COUNT],
            warmed_poses: [[false; BuddyPose::ALL.len()]; BuddyIconId::TOTAL_COUNT],
            custom_cache: HashMap::new(),
            custom_order: VecDeque::new(),
            evicted_custom_images: Vec::new(),
        }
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

        let built = build_icon_render_image(icon, pose, wrapped_frame)?;
        if let Some(entry) = self.builtin_frames.get_mut(slot) {
            *entry = Some(Arc::clone(&built));
        }
        Ok(built)
    }

    /// Returns the cached pre-upscaled BGRA8 GPUI `RenderImage` for a Pack 1 Fitness Frenzy species, pose, and frame.
    pub fn builtin_image(
        &mut self,
        species: BuddySpecies,
        pose: BuddyPose,
        frame_index: usize,
    ) -> Result<Arc<RenderImage>, SpriteError> {
        self.icon_image(BuddyIconId::FitnessFrenzy(species), pose, frame_index)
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

    /// Returns all animation frames for a Pack 1 Fitness Frenzy `(species, pose)` on first call.
    pub fn take_pose_frames_to_warm(
        &mut self,
        species: BuddySpecies,
        pose: BuddyPose,
    ) -> Result<Option<Vec<Arc<RenderImage>>>, SpriteError> {
        self.take_icon_pose_frames_to_warm(BuddyIconId::FitnessFrenzy(species), pose)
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

/// Renders a 64x64 Retina BGRA8 `RenderImage` for any registered `BuddyIconId` pack variant.
fn build_icon_render_image(
    icon: BuddyIconId,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<Arc<RenderImage>, SpriteError> {
    match icon {
        BuddyIconId::FitnessFrenzy(species) => {
            build_builtin_render_image(species, pose, frame_index)
        }
        BuddyIconId::CodeBuddyStandard(buddy) => {
            let bgra = render_standard_buddy_bgra(buddy, pose, frame_index);
            wrap_bgra_render_image(STANDARD_SPRITE_PIXEL_DIM, STANDARD_SPRITE_PIXEL_DIM, bgra)
        }
        BuddyIconId::Agent(kind) => {
            let bgra = render_agent_buddy_bgra(kind, pose, frame_index);
            wrap_bgra_render_image(AGENT_SPRITE_PIXEL_DIM, AGENT_SPRITE_PIXEL_DIM, bgra)
        }
    }
}

/// Composes a built-in 32x32 Fitness Frenzy sprite and upscales it 2x nearest-neighbor directly to a 64x64 BGRA8 `RenderImage`.
fn build_builtin_render_image(
    species: BuddySpecies,
    pose: BuddyPose,
    frame_index: usize,
) -> Result<Arc<RenderImage>, SpriteError> {
    let base = render_buddy_base_sprite(species, pose, frame_index)?;
    let bgra = upscale_nearest_impl(
        &base.rgba,
        BUDDY_SPRITE_GRID_SIZE,
        BUDDY_SPRITE_GRID_SIZE,
        BUDDY_SPRITE_UPSCALE_FACTOR as usize,
        true,
    );
    wrap_bgra_render_image(TARGET_RETINA_SPRITE_PX, TARGET_RETINA_SPRITE_PX, bgra)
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

/// Logical 32x32 RGBA pixel canvas for compositing Fitness Frenzy Buddy sprite frames.
struct PixelCanvas {
    /// Row-major 32x32x4 RGBA pixel buffer.
    rgba: Vec<u8>,
}

impl PixelCanvas {
    /// Allocates a transparent 32x32 RGBA pixel canvas.
    fn new() -> Self {
        Self {
            rgba: vec![0u8; BUDDY_SPRITE_GRID_SIZE * BUDDY_SPRITE_GRID_SIZE * RGBA_BYTES_PER_PIXEL],
        }
    }

    /// Writes `color` at `(x, y)` if inside the 32x32 canvas bounds, silently clipping out-of-bounds pixels.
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

    /// Blits non-transparent pixels from `src` in `sheet` onto `dst` with integer `scale` and optional RGB tint multiplication.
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

    /// Consumes the canvas into a 32x32 `RgbaSpriteBuffer`.
    fn into_buffer(self) -> RgbaSpriteBuffer {
        RgbaSpriteBuffer {
            width: BUDDY_SPRITE_GRID_SIZE as u32,
            height: BUDDY_SPRITE_GRID_SIZE as u32,
            rgba: self.rgba,
        }
    }
}

/// Multiplies an 8-bit color `channel` by normalized `factor / 255` with nearest-integer rounding.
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
