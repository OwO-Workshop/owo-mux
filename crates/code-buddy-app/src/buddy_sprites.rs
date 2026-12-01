use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use code_buddy_core::{
    BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyPose, BuddySpecies, CustomSpriteGrid,
    species_index,
};
use gpui::{Image, ImageFormat};

/// Logical display width and height of a Buddy pixel-art sprite in GPUI logical pixels.
pub const BUDDY_SPRITE_LOGICAL_PX: f32 = 32.0;
/// Integer nearest-neighbor pre-upscale factor turning 16x16 art into 64x64 Retina device pixels (1:1 at 2x scale).
pub const BUDDY_SPRITE_UPSCALE_FACTOR: u32 = 4;
/// Target Retina physical pixel dimension (`16 * 4 = 64` px) for nearest-neighbor sprite buffers.
const TARGET_RETINA_SPRITE_PX: u32 = BUDDY_SPRITE_GRID_SIZE as u32 * BUDDY_SPRITE_UPSCALE_FACTOR;
/// Maximum allowed output width or height after upscaling to bound memory usage.
const MAX_UPSCALED_SPRITE_DIM: u32 = 512;
/// Maximum number of cached custom sprite textures retained in `BuddySpriteAtlas`.
const MAX_CACHED_CUSTOM_SPRITES: usize = 64;
/// Number of bytes per RGBA pixel.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Maximum raw bytes carried by a single uncompressed DEFLATE stored block (RFC 1951).
const MAX_DEFLATE_STORED_BLOCK_LEN: usize = u16::MAX as usize;
/// Standard 8-byte PNG file signature (RFC 2083).
const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
/// PNG bit depth (8 bits per RGBA channel).
const PNG_BIT_DEPTH_8: u8 = 8;
/// PNG color type 6 (Truecolour with alpha — RGBA).
const PNG_COLOR_TYPE_RGBA: u8 = 6;
/// PNG filter method 0 (None) prepended to each scanline.
const PNG_FILTER_NONE: u8 = 0;
/// Zlib header bytes (`CMF=0x78` deflate/32K window, `FLG=0x01` valid FCHECK).
const ZLIB_HEADER_UNCOMPRESSED: [u8; 2] = [0x78, 0x01];
/// IEEE 802.3 reflected CRC-32 polynomial used by PNG chunks.
const CRC32_POLYNOMIAL: u32 = 0xEDB8_8320;
/// Prime modulus for zlib Adler-32 checksums (RFC 1950).
const ADLER32_MODULO: u32 = 65_521;

/// Raw RGBA pixel buffer produced by pixel-art synthesis or nearest-neighbor upscaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaSpriteBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Typed errors returned by sprite upscaling and PNG encoding helpers.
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
        }
    }
}

impl std::error::Error for SpriteError {}

/// Pre-upscaled GPUI image cache for all built-in Buddy species/poses/frames plus custom sprites.
pub struct BuddySpriteAtlas {
    builtin_frames: Vec<Arc<Image>>,
    custom_cache: HashMap<u64, Arc<Image>>,
}

impl Default for BuddySpriteAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl BuddySpriteAtlas {
    /// Pre-synthesizes and integer-upscales every built-in Buddy animation frame into cached GPUI images.
    pub fn new() -> Self {
        let total = BuddySpecies::ALL.len() * BuddyPose::ALL.len() * BUDDY_ANIMATION_FRAME_COUNT;
        let mut builtin_frames = Vec::with_capacity(total);

        for species in BuddySpecies::ALL {
            for pose in BuddyPose::ALL {
                for frame_index in 0..BUDDY_ANIMATION_FRAME_COUNT {
                    let base = render_buddy_base_sprite(species, pose, frame_index);
                    let image = build_gpui_image_from_rgba(
                        &base.rgba,
                        base.width,
                        base.height,
                        BUDDY_SPRITE_UPSCALE_FACTOR,
                    )
                    .unwrap_or_else(|_| Arc::new(Image::empty()));
                    builtin_frames.push(image);
                }
            }
        }

        Self {
            builtin_frames,
            custom_cache: HashMap::new(),
        }
    }

    /// Returns the cached pre-upscaled GPUI image for a built-in species, pose, and animation frame.
    pub fn builtin_image(
        &self,
        species: BuddySpecies,
        pose: BuddyPose,
        frame_index: usize,
    ) -> Arc<Image> {
        let wrapped_frame = frame_index % BUDDY_ANIMATION_FRAME_COUNT;
        let slot = (species_index(species) * BuddyPose::ALL.len() + pose.index())
            * BUDDY_ANIMATION_FRAME_COUNT
            + wrapped_frame;
        self.builtin_frames
            .get(slot)
            .cloned()
            .unwrap_or_else(|| Arc::new(Image::empty()))
    }

    /// Returns all 4 cached frames for `(species, pose)` so callers can pre-warm the GPU atlas.
    pub fn pose_frames(&self, species: BuddySpecies, pose: BuddyPose) -> [Arc<Image>; 4] {
        [
            self.builtin_image(species, pose, 0),
            self.builtin_image(species, pose, 1),
            self.builtin_image(species, pose, 2),
            self.builtin_image(species, pose, 3),
        ]
    }

    /// Returns a cached integer-upscaled GPUI image for a validated custom RGBA sprite grid.
    pub fn custom_image(&mut self, grid: &CustomSpriteGrid) -> Result<Arc<Image>, SpriteError> {
        if let Some(cached) = self.custom_cache.get(&grid.content_hash) {
            return Ok(Arc::clone(cached));
        }

        let max_side = grid.width.max(grid.height).max(1);
        let integer_scale = (TARGET_RETINA_SPRITE_PX / max_side).max(1);
        let image = build_gpui_image_from_rgba(&grid.rgba, grid.width, grid.height, integer_scale)?;

        if self.custom_cache.len() >= MAX_CACHED_CUSTOM_SPRITES {
            self.custom_cache.clear();
        }
        self.custom_cache
            .insert(grid.content_hash, Arc::clone(&image));
        Ok(image)
    }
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

    let dst_len = checked_rgba_byte_len(dst_width, dst_height)?;
    let mut dst_rgba = vec![0u8; dst_len];

    let src_w = src_width as usize;
    let src_h = src_height as usize;
    let dst_w = dst_width as usize;
    let scale_usize = scale as usize;

    for sy in 0..src_h {
        let src_row_offset = sy * src_w * RGBA_BYTES_PER_PIXEL;
        let dst_block_y = sy * scale_usize;

        for sx in 0..src_w {
            let src_px_offset = src_row_offset + sx * RGBA_BYTES_PER_PIXEL;
            let pixel = &src_rgba[src_px_offset..src_px_offset + RGBA_BYTES_PER_PIXEL];
            let dst_block_x = sx * scale_usize;

            for dy in 0..scale_usize {
                let row_start = (dst_block_y + dy) * dst_w * RGBA_BYTES_PER_PIXEL;
                for dx in 0..scale_usize {
                    let dst_px_offset = row_start + (dst_block_x + dx) * RGBA_BYTES_PER_PIXEL;
                    dst_rgba[dst_px_offset..dst_px_offset + RGBA_BYTES_PER_PIXEL]
                        .copy_from_slice(pixel);
                }
            }
        }
    }

    Ok(RgbaSpriteBuffer {
        width: dst_width,
        height: dst_height,
        rgba: dst_rgba,
    })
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

    let row_bytes = (width as usize)
        .checked_mul(RGBA_BYTES_PER_PIXEL)
        .ok_or(SpriteError::ArithmeticOverflow)?;
    let raw_scanlines_len = (height as usize)
        .checked_mul(
            row_bytes
                .checked_add(1)
                .ok_or(SpriteError::ArithmeticOverflow)?,
        )
        .ok_or(SpriteError::ArithmeticOverflow)?;
    let mut scanlines = Vec::with_capacity(raw_scanlines_len);
    for row in rgba.chunks_exact(row_bytes) {
        scanlines.push(PNG_FILTER_NONE);
        scanlines.extend_from_slice(row);
    }

    let zlib_payload = wrap_zlib_uncompressed(&scanlines);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(PNG_BIT_DEPTH_8);
    ihdr.push(PNG_COLOR_TYPE_RGBA);
    ihdr.push(0); // Compression method: deflate
    ihdr.push(0); // Filter method: adaptive
    ihdr.push(0); // Interlace method: none

    let mut png = Vec::with_capacity(PNG_SIGNATURE.len() + 64 + zlib_payload.len());
    png.extend_from_slice(&PNG_SIGNATURE);
    append_png_chunk(&mut png, *b"IHDR", &ihdr)?;
    append_png_chunk(&mut png, *b"IDAT", &zlib_payload)?;
    append_png_chunk(&mut png, *b"IEND", &[])?;
    Ok(png)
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
            let block_len = chunk.len() as u16;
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

fn append_png_chunk(
    out: &mut Vec<u8>,
    chunk_type: [u8; 4],
    data: &[u8],
) -> Result<(), SpriteError> {
    let len = u32::try_from(data.len()).map_err(|_| SpriteError::ArithmeticOverflow)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_png(&chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(())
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
// 16x16 Pixel-Art Animal Buddy Synthesis (6 species x 4 poses x 4 frames)
// ---------------------------------------------------------------------------

type Rgba = [u8; 4];

const WHITE: Rgba = [255, 255, 255, 255];
const EYE_BLACK: Rgba = [24, 28, 38, 255];
const KEYBOARD_DECK: Rgba = [38, 46, 66, 255];
const KEYBOARD_BORDER: Rgba = [64, 78, 108, 255];
const KEY_GLOW_A: Rgba = [52, 211, 153, 255];
const KEY_GLOW_B: Rgba = [56, 189, 248, 255];
const ALERT_AMBER: Rgba = [251, 191, 36, 255];
const ALERT_CREAM: Rgba = [255, 247, 214, 255];
const SLEEP_BLUE: Rgba = [147, 197, 253, 255];
const SLEEP_PALE: Rgba = [203, 213, 225, 255];
const ALARM_RED: Rgba = [248, 113, 113, 255];
const ALARM_BRIGHT: Rgba = [254, 202, 202, 255];
const YUZU_LEAF: Rgba = [102, 187, 106, 255];

#[derive(Clone, Copy)]
struct SpeciesPalette {
    primary: Rgba,
    secondary: Rgba,
    dark: Rgba,
    accent: Rgba,
}

fn palette_for_species(species: BuddySpecies) -> SpeciesPalette {
    match species {
        BuddySpecies::RedPanda => SpeciesPalette {
            primary: [217, 93, 57, 255],
            secondary: [255, 243, 226, 255],
            dark: [59, 35, 24, 255],
            accent: [244, 143, 177, 255],
        },
        BuddySpecies::Cat => SpeciesPalette {
            primary: [242, 166, 90, 255],
            secondary: [255, 245, 228, 255],
            dark: [74, 52, 46, 255],
            accent: [244, 143, 177, 255],
        },
        BuddySpecies::Frog => SpeciesPalette {
            primary: [76, 175, 80, 255],
            secondary: [185, 246, 202, 255],
            dark: [27, 67, 50, 255],
            accent: [255, 138, 128, 255],
        },
        BuddySpecies::Fox => SpeciesPalette {
            primary: [239, 108, 0, 255],
            secondary: [250, 248, 245, 255],
            dark: [46, 31, 27, 255],
            accent: [255, 213, 79, 255],
        },
        BuddySpecies::Capybara => SpeciesPalette {
            primary: [141, 110, 99, 255],
            secondary: [188, 170, 164, 255],
            dark: [78, 52, 46, 255],
            accent: [255, 167, 38, 255],
        },
        BuddySpecies::Owl => SpeciesPalette {
            primary: [126, 140, 224, 255],
            secondary: [237, 231, 246, 255],
            dark: [49, 46, 129, 255],
            accent: [255, 179, 0, 255],
        },
    }
}

struct PixelCanvas {
    rgba: Vec<u8>,
}

impl PixelCanvas {
    fn new() -> Self {
        Self {
            rgba: vec![0u8; BUDDY_SPRITE_GRID_SIZE * BUDDY_SPRITE_GRID_SIZE * RGBA_BYTES_PER_PIXEL],
        }
    }

    fn set(&mut self, x: i32, y: i32, color: Rgba) {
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

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgba) {
        for py in y..(y + h) {
            for px in x..(x + w) {
                self.set(px, py, color);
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

/// Synthesizes a 16x16 pixel-art RGBA sprite for the given species, pose, and animation frame.
pub fn render_buddy_base_sprite(
    species: BuddySpecies,
    pose: BuddyPose,
    frame_index: usize,
) -> RgbaSpriteBuffer {
    let frame = frame_index % BUDDY_ANIMATION_FRAME_COUNT;
    let palette = palette_for_species(species);
    let mut canvas = PixelCanvas::new();

    let (dx, dy) = match pose {
        BuddyPose::Typing => (0, if frame % 2 == 1 { 1 } else { 0 }),
        BuddyPose::Waving => (0, if frame == 1 || frame == 3 { -1 } else { 0 }),
        BuddyPose::Snoozing => (0, if frame >= 2 { 1 } else { 0 }),
        BuddyPose::Alarmed => match frame {
            0 => (-1, 0),
            1 => (1, -1),
            2 => (-1, 0),
            _ => (1, 0),
        },
    };

    draw_species_body(&mut canvas, species, palette, dx, dy, frame);
    draw_species_eyes_and_mouth(&mut canvas, species, palette, pose, dx, dy, frame);
    draw_pose_overlay(&mut canvas, palette, pose, dx, dy, frame);

    canvas.into_buffer()
}

fn draw_species_body(
    canvas: &mut PixelCanvas,
    species: BuddySpecies,
    p: SpeciesPalette,
    dx: i32,
    dy: i32,
    frame: usize,
) {
    match species {
        BuddySpecies::RedPanda => {
            // Striped bushy tail wagging subtly on the left.
            let tail_shift = if frame.is_multiple_of(2) { 0 } else { -1 };
            canvas.rect(dx + 1, dy + 8 + tail_shift, 2, 5, p.primary);
            canvas.set(dx + 1, dy + 9 + tail_shift, p.dark);
            canvas.set(dx + 2, dy + 11 + tail_shift, p.dark);
            // Rounded ears with cream rims.
            canvas.rect(dx + 3, dy + 2, 3, 2, p.dark);
            canvas.set(dx + 3, dy + 2, p.secondary);
            canvas.rect(dx + 9, dy + 2, 3, 2, p.dark);
            canvas.set(dx + 11, dy + 2, p.secondary);
            // Head + cream cheek patches + eyebrow spots.
            canvas.rect(dx + 3, dy + 4, 9, 5, p.primary);
            canvas.rect(dx + 3, dy + 7, 2, 2, p.secondary);
            canvas.rect(dx + 10, dy + 7, 2, 2, p.secondary);
            canvas.set(dx + 5, dy + 5, p.secondary);
            canvas.set(dx + 9, dy + 5, p.secondary);
            canvas.rect(dx + 6, dy + 7, 3, 2, p.secondary);
            canvas.set(dx + 7, dy + 7, p.dark);
            // Body with dark cocoa belly.
            canvas.rect(dx + 4, dy + 9, 7, 4, p.primary);
            canvas.rect(dx + 5, dy + 10, 5, 3, p.dark);
        }
        BuddySpecies::Cat => {
            // Curling tail on left.
            let tail_y = if frame.is_multiple_of(2) { 6 } else { 7 };
            canvas.rect(dx + 1, dy + tail_y, 2, 6, p.primary);
            canvas.set(dx + 1, dy + tail_y, p.secondary);
            // Pointed triangular ears with pink insides.
            canvas.set(dx + 3, dy + 1, p.primary);
            canvas.rect(dx + 3, dy + 2, 2, 2, p.primary);
            canvas.set(dx + 4, dy + 3, p.accent);
            canvas.set(dx + 11, dy + 1, p.primary);
            canvas.rect(dx + 10, dy + 2, 2, 2, p.primary);
            canvas.set(dx + 10, dy + 3, p.accent);
            // Head + forehead tabby stripes + whiskers.
            canvas.rect(dx + 3, dy + 4, 9, 5, p.primary);
            canvas.set(dx + 6, dy + 4, p.dark);
            canvas.set(dx + 8, dy + 4, p.dark);
            canvas.rect(dx + 5, dy + 7, 5, 2, p.secondary);
            canvas.set(dx + 7, dy + 7, p.accent);
            canvas.set(dx + 2, dy + 7, p.secondary);
            canvas.set(dx + 12, dy + 7, p.secondary);
            // Body with cream chest.
            canvas.rect(dx + 4, dy + 9, 7, 4, p.primary);
            canvas.rect(dx + 6, dy + 9, 3, 4, p.secondary);
        }
        BuddySpecies::Frog => {
            // Top-mounted frog eye domes.
            canvas.rect(dx + 3, dy + 2, 3, 3, p.primary);
            canvas.rect(dx + 9, dy + 2, 3, 3, p.primary);
            // Wide frog head + rosy cheeks.
            canvas.rect(dx + 2, dy + 5, 11, 4, p.primary);
            canvas.set(dx + 3, dy + 7, p.accent);
            canvas.set(dx + 11, dy + 7, p.accent);
            // Plump body + lime belly.
            canvas.rect(dx + 3, dy + 9, 9, 4, p.primary);
            canvas.rect(dx + 5, dy + 9, 5, 4, p.secondary);
        }
        BuddySpecies::Fox => {
            // Fluffy white-tipped tail on left.
            let tail_shift = if frame.is_multiple_of(2) { 0 } else { 1 };
            canvas.rect(dx + 1, dy + 7 + tail_shift, 2, 5, p.primary);
            canvas.rect(dx + 1, dy + 7 + tail_shift, 2, 2, p.secondary);
            // Tall dark-tipped fox ears.
            canvas.set(dx + 3, dy + 1, p.dark);
            canvas.rect(dx + 3, dy + 2, 2, 2, p.primary);
            canvas.set(dx + 11, dy + 1, p.dark);
            canvas.rect(dx + 10, dy + 2, 2, 2, p.primary);
            // Head with fluffy white cheek flares & pointed dark nose.
            canvas.rect(dx + 3, dy + 4, 9, 5, p.primary);
            canvas.rect(dx + 2, dy + 7, 3, 2, p.secondary);
            canvas.rect(dx + 10, dy + 7, 3, 2, p.secondary);
            canvas.rect(dx + 6, dy + 7, 3, 2, p.secondary);
            canvas.set(dx + 7, dy + 8, p.dark);
            // Body with snow-white chest.
            canvas.rect(dx + 4, dy + 9, 7, 4, p.primary);
            canvas.rect(dx + 6, dy + 9, 3, 4, p.secondary);
        }
        BuddySpecies::Capybara => {
            // Iconic little yuzu citrus perched on the head.
            canvas.set(dx + 7, dy + 1, YUZU_LEAF);
            canvas.rect(dx + 6, dy + 2, 3, 2, p.accent);
            // Small rounded side ears.
            canvas.set(dx + 3, dy + 4, p.dark);
            canvas.set(dx + 11, dy + 4, p.dark);
            // Boxy chill capybara head + prominent snout.
            canvas.rect(dx + 3, dy + 4, 9, 5, p.primary);
            canvas.rect(dx + 5, dy + 7, 5, 2, p.dark);
            // Cozy round body + soft tan belly.
            canvas.rect(dx + 3, dy + 9, 9, 4, p.primary);
            canvas.rect(dx + 5, dy + 10, 5, 3, p.secondary);
        }
        BuddySpecies::Owl => {
            // Feathery ear tufts.
            canvas.set(dx + 3, dy + 2, p.dark);
            canvas.set(dx + 4, dy + 3, p.primary);
            canvas.set(dx + 11, dy + 2, p.dark);
            canvas.set(dx + 10, dy + 3, p.primary);
            // Round owl head + cream facial disc + golden beak.
            canvas.rect(dx + 3, dy + 3, 9, 6, p.primary);
            canvas.rect(dx + 4, dy + 4, 7, 4, p.secondary);
            canvas.set(dx + 7, dy + 7, p.accent);
            canvas.set(dx + 7, dy + 8, p.accent);
            // Winged body + speckled cream belly.
            canvas.rect(dx + 3, dy + 9, 9, 4, p.primary);
            canvas.rect(dx + 3, dy + 9, 1, 4, p.dark);
            canvas.rect(dx + 11, dy + 9, 1, 4, p.dark);
            canvas.rect(dx + 5, dy + 9, 5, 4, p.secondary);
            canvas.set(dx + 6, dy + 10, p.primary);
            canvas.set(dx + 8, dy + 11, p.primary);
        }
    }
}

fn draw_species_eyes_and_mouth(
    canvas: &mut PixelCanvas,
    species: BuddySpecies,
    p: SpeciesPalette,
    pose: BuddyPose,
    dx: i32,
    dy: i32,
    frame: usize,
) {
    let (left_eye_x, right_eye_x, eye_y) = match species {
        BuddySpecies::Frog => (dx + 4, dx + 10, dy + 3),
        BuddySpecies::Owl => (dx + 5, dx + 9, dy + 5),
        _ => (dx + 5, dx + 9, dy + 6),
    };

    match pose {
        BuddyPose::Snoozing => {
            // Peaceful closed eyelids.
            canvas.set(left_eye_x, eye_y, p.dark);
            canvas.set(left_eye_x + 1, eye_y, p.dark);
            canvas.set(right_eye_x - 1, eye_y, p.dark);
            canvas.set(right_eye_x, eye_y, p.dark);
        }
        BuddyPose::Alarmed => {
            // Wide startled eyes + surprised mouth.
            canvas.rect(left_eye_x - 1, eye_y - 1, 2, 2, WHITE);
            canvas.set(left_eye_x, eye_y, EYE_BLACK);
            canvas.rect(right_eye_x, eye_y - 1, 2, 2, WHITE);
            canvas.set(right_eye_x, eye_y, EYE_BLACK);
            if species != BuddySpecies::Owl {
                canvas.set(dx + 7, dy + 8, ALARM_RED);
            }
        }
        BuddyPose::Typing | BuddyPose::Waving => {
            // Bright expressive eyes with subtle blink on frame 3 of Waving.
            let blink = pose == BuddyPose::Waving && frame == 3;
            if blink {
                canvas.set(left_eye_x, eye_y, EYE_BLACK);
                canvas.set(right_eye_x, eye_y, EYE_BLACK);
            } else {
                if matches!(species, BuddySpecies::Frog | BuddySpecies::Owl) {
                    canvas.set(left_eye_x - 1, eye_y, WHITE);
                    canvas.set(right_eye_x + 1, eye_y, WHITE);
                }
                canvas.set(left_eye_x, eye_y, EYE_BLACK);
                canvas.set(right_eye_x, eye_y, EYE_BLACK);
            }
        }
    }
}

fn draw_pose_overlay(
    canvas: &mut PixelCanvas,
    p: SpeciesPalette,
    pose: BuddyPose,
    dx: i32,
    dy: i32,
    frame: usize,
) {
    match pose {
        BuddyPose::Typing => {
            // Compact dark laptop/keyboard deck at the bottom.
            canvas.rect(2, 13, 12, 3, KEYBOARD_DECK);
            canvas.rect(2, 13, 12, 1, KEYBOARD_BORDER);
            // Animated glowing code keys alternating left/right.
            let left_glow = if frame.is_multiple_of(2) {
                KEY_GLOW_A
            } else {
                KEY_GLOW_B
            };
            let right_glow = if frame.is_multiple_of(2) {
                KEY_GLOW_B
            } else {
                KEY_GLOW_A
            };
            canvas.rect(4, 14, 2, 1, left_glow);
            canvas.rect(10, 14, 2, 1, right_glow);
            // Alternating typing paws tapping the keys.
            let left_paw_y = if frame == 0 || frame == 3 { 13 } else { 12 };
            let right_paw_y = if frame == 2 || frame == 3 { 13 } else { 12 };
            canvas.rect(dx + 4, left_paw_y, 2, 2, p.dark);
            canvas.rect(dx + 9, right_paw_y, 2, 2, p.dark);
        }
        BuddyPose::Waving => {
            // Planted feet.
            canvas.rect(dx + 4, 13, 2, 2, p.dark);
            canvas.rect(dx + 9, 13, 2, 2, p.dark);
            // Raised waving paw sweeping left/right across frames.
            let paw_x = match frame {
                0 => 12,
                1 => 13,
                2 => 12,
                _ => 11,
            };
            canvas.rect(paw_x, dy + 8, 2, 3, p.primary);
            canvas.set(paw_x, dy + 8, p.secondary);
            // Bobbing bright amber `!` attention glyph in the upper-right corner.
            let bang_y = if frame.is_multiple_of(2) { 0 } else { 1 };
            let bang_color = if frame.is_multiple_of(2) {
                ALERT_AMBER
            } else {
                ALERT_CREAM
            };
            canvas.rect(14, bang_y, 2, 3, bang_color);
            canvas.rect(14, bang_y + 4, 2, 1, ALERT_AMBER);
        }
        BuddyPose::Snoozing => {
            // Tucked paws resting peacefully.
            canvas.rect(dx + 4, 13, 3, 2, p.dark);
            canvas.rect(dx + 8, 13, 3, 2, p.dark);
            // Drifting `zZz` glyphs rising gently across frames 0..3.
            let z_offset = frame as i32;
            let z_top_y = (4 - z_offset).max(0);
            let z_color = if frame.is_multiple_of(2) {
                SLEEP_BLUE
            } else {
                SLEEP_PALE
            };
            // Upper floating `z` (3x3 pixel glyph).
            canvas.rect(12, z_top_y, 3, 1, z_color);
            canvas.set(13, z_top_y + 1, z_color);
            canvas.rect(12, z_top_y + 2, 3, 1, z_color);
            // Secondary smaller trailing `z` dot when higher up.
            if frame >= 1 {
                canvas.set(11, (z_top_y + 3).min(7), SLEEP_PALE);
                canvas.set(12, (z_top_y + 4).min(8), SLEEP_BLUE);
            }
        }
        BuddyPose::Alarmed => {
            // Shaking braced paws.
            canvas.rect(dx + 4, 13, 2, 2, p.dark);
            canvas.rect(dx + 9, 13, 2, 2, p.dark);
            // Flashing crimson `!` and alert sparks at top corners.
            let spark_color = if frame.is_multiple_of(2) {
                ALARM_RED
            } else {
                ALARM_BRIGHT
            };
            canvas.rect(14, 0, 2, 3, ALARM_RED);
            canvas.rect(14, 4, 2, 1, spark_color);
            if frame.is_multiple_of(2) {
                canvas.set(0, 1, spark_color);
                canvas.set(1, 2, ALARM_RED);
            } else {
                canvas.set(1, 0, spark_color);
                canvas.set(0, 3, ALARM_RED);
            }
        }
    }
}
