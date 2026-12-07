use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ambient::AmbientPreset;
use crate::buddies::{
    CustomBuddyCharacter, CustomSpriteGrid, LocalBuddyPack, MAX_CUSTOM_SPRITE_DIM,
};
use crate::json::{JsonValue, decode_base64_bounded, encode_base64, parse_json};
use crate::session_persistence::{
    ensure_private_directory, legacy_app_support_fallback_path, write_bytes_file_atomic,
    write_text_file_atomic,
};
use crate::theme::{ThemeColors, ThemePreset, format_hex_rgb_color, parse_hex_rgb_color};

/// Relative path under `$HOME` for the modular local custom assets directory on macOS.
pub const DEFAULT_ASSETS_DIR_RELATIVE_PATH: &str = "Library/Application Support/owo/mux/assets";
/// Legacy 1-release fallback relative path under `$HOME` for `assets/`.
pub const LEGACY_ASSETS_DIR_RELATIVE_PATH: &str = "Library/Application Support/owo-mux/assets";
/// Current schema version written to and accepted from local custom asset JSON files.
pub const ASSET_SCHEMA_VERSION: u32 = 1;
/// Maximum byte length of a validated asset slug (`^[a-z0-9][a-z0-9_-]{0,47}$`).
pub const MAX_ASSET_ID_LEN: usize = 48;
/// Maximum Unicode scalar count for human-readable custom asset display labels.
pub const MAX_ASSET_LABEL_CHARS: usize = 48;
/// Maximum Unicode scalar count for optional custom Buddy character descriptions.
pub const MAX_ASSET_DESCRIPTION_CHARS: usize = 160;
/// Maximum number of saved custom assets permitted per category (`palettes`, `ambients`, `buddies`) to bound disk scans and memory.
pub const MAX_ASSETS_PER_CATEGORY: usize = 128;
/// Maximum serialized byte size of a custom palette JSON file (`16 KiB` easily holds 20 hex tokens and metadata).
pub const MAX_PALETTE_JSON_BYTES: usize = 16_384;
/// Maximum serialized byte size of a custom declarative ambient JSON file (`64 KiB` bounds procedural specs safely).
pub const MAX_AMBIENT_JSON_BYTES: usize = 65_536;
/// Maximum serialized byte size of a custom Buddy `manifest.json` file (`64 KiB` bounds metadata and frame references).
pub const MAX_BUDDY_MANIFEST_JSON_BYTES: usize = 65_536;
/// Maximum serialized byte size of `selections.json` (`8 KiB`).
pub const MAX_SELECTIONS_JSON_BYTES: usize = 8_192;
/// Maximum number of animation frames per state (`idle`, `working`, `attention`, `error`) matching built-in 8-frame sheets.
pub const MAX_BUDDY_FRAMES_PER_STATE: usize = 8;
/// Maximum encoded byte size per stored custom Buddy frame file (`128 KiB` covers 128x128 RGBA and compact PNG frames).
pub const MAX_BUDDY_FRAME_FILE_BYTES: usize = 131_072;
/// Maximum number of local Buddy sprite packs loaded from `assets/packs/`.
pub const MAX_LOCAL_BUDDY_PACKS: usize = 16;
/// Maximum number of characters allowed inside a single local Buddy sprite pack manifest.
pub const MAX_CHARACTERS_PER_PACK: usize = 32;
/// Maximum number of animation frames per pose in a local Buddy sprite pack strip.
pub const MAX_PACK_FRAMES_PER_POSE: usize = 16;
/// Maximum serialized byte size of a local Buddy pack `pack.json` manifest (`64 KiB`).
pub const MAX_PACK_MANIFEST_JSON_BYTES: usize = 65_536;
/// Maximum encoded byte size of a local Buddy pack sprite strip PNG (`2 MiB`).
pub const MAX_PACK_STRIP_PNG_BYTES: usize = 2_097_152;
/// Maximum width or height in pixels allowed for a local Buddy pack sprite strip PNG (`128 * 16 = 2048`).
pub const MAX_PACK_STRIP_DIM: u32 = 2_048;
/// Stable wire prefix identifying a character belonging to a local Buddy sprite pack (`"pack:<pack-id>:<char-id>"`).
pub const LOCAL_PACK_BUDDY_PREFIX: &str = "pack:";
/// Maximum byte length of a validated relative PNG path inside a local Buddy pack manifest.
const MAX_PACK_RELATIVE_PATH_BYTES: usize = 128;
/// Maximum nested path segments permitted for a relative PNG path inside a local Buddy pack.
const MAX_PACK_RELATIVE_PATH_SEGMENTS: usize = 4;
/// Maximum row or column dimension accepted for compact text `pixel_grid` Buddy frames (`64x64` keeps inline JSON small).
pub const MAX_PIXEL_GRID_DIM: u32 = 64;
/// Maximum number of background gradient stops in a declarative custom ambient spec.
pub const MAX_AMBIENT_GRADIENT_STOPS: usize = 8;
/// Maximum number of procedural wave/nebula/caustic layers in a custom ambient spec.
pub const MAX_AMBIENT_WAVE_LAYERS: usize = 8;
/// Maximum number of animated particle groups in a custom ambient spec.
pub const MAX_AMBIENT_PARTICLE_GROUPS: usize = 8;
/// Maximum number of animated particles per group so 24 FPS rendering stays lightweight.
pub const MAX_AMBIENT_PARTICLES_PER_GROUP: usize = 32;
/// Maximum number of periodic streak/burst events in a custom ambient spec.
pub const MAX_AMBIENT_PERIODIC_EVENTS: usize = 4;
/// Minimum repeat period in milliseconds for periodic custom ambient events (1 second prevents strobe flickering).
pub const MIN_AMBIENT_EVENT_PERIOD_MS: u64 = 1_000;
/// Maximum repeat period in milliseconds for periodic custom ambient events (5 minutes).
pub const MAX_AMBIENT_EVENT_PERIOD_MS: u64 = 300_000;
/// Minimum active duration in milliseconds for periodic custom ambient events (200 ms ensures visibility at 24 FPS).
pub const MIN_AMBIENT_EVENT_DURATION_MS: u64 = 200;
/// Standard 8-byte PNG signature validated on stored custom Buddy PNG frames.
const PNG_MAGIC_HEADER: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
/// Minimum byte length of a PNG file containing its 8-byte signature and 25-byte `IHDR` chunk (`8 + 4 + 4 + 13 + 4`).
const MIN_PNG_IHDR_BYTES: usize = 33;
/// Number of RGBA bytes per pixel.
const RGBA_BYTES_PER_PIXEL: usize = 4;
/// Subdirectory name storing custom palette JSON files under `assets/`.
const PALETTES_SUBDIR: &str = "palettes";
/// Subdirectory name storing custom ambient JSON files under `assets/`.
const AMBIENTS_SUBDIR: &str = "ambients";
/// Subdirectory name storing custom Buddy sprite directories under `assets/`.
const BUDDIES_SUBDIR: &str = "buddies";
/// Subdirectory name storing modular local Buddy sprite packs under `assets/`.
const PACKS_SUBDIR: &str = "packs";
/// Filename storing persisted active custom palette and workspace Buddy selections under `assets/`.
const SELECTIONS_FILENAME: &str = "selections.json";
/// Filename storing custom Buddy metadata and frame descriptors inside `assets/buddies/<id>/`.
const BUDDY_MANIFEST_FILENAME: &str = "manifest.json";
/// Filename storing local Buddy sprite pack metadata and character strip descriptors inside `assets/packs/<id>/`.
const PACK_MANIFEST_FILENAME: &str = "pack.json";

/// Logical category of a modular custom asset stored under `assets/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssetCategory {
    /// Custom 20-token color palette (`assets/palettes/<id>.json`).
    Palette,
    /// Declarative procedural ambient bar preset (`assets/ambients/<id>.json`).
    Ambient,
    /// Multi-state custom Buddy character (`assets/buddies/<id>/manifest.json` + frames).
    Buddy,
    /// Modular local Buddy sprite pack (`assets/packs/<id>/pack.json` + strip PNGs).
    BuddyPack,
}

impl AssetCategory {
    /// Canonical lowercase wire name for error reporting and serialization.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Palette => "palette",
            Self::Ambient => "ambient",
            Self::Buddy => "buddy",
            Self::BuddyPack => "buddy_pack",
        }
    }
}

/// Typed domain errors returned by local asset validation, parsing, and atomic persistence (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetError {
    /// Supplied slug violated `^[a-z0-9][a-z0-9_-]{0,47}$` or attempted path traversal.
    InvalidId { id: String, reason: String },
    /// Supplied slug collides with a built-in preset identifier in the same category.
    ReservedId { category: AssetCategory, id: String },
    /// Input or on-disk file exceeded the category's bounded byte limit.
    PayloadTooLarge {
        category: AssetCategory,
        max_bytes: usize,
        actual_bytes: usize,
    },
    /// Asset schema, color token, frame format, or numeric range failed validation (`PROG-064`).
    Validation {
        category: AssetCategory,
        message: String,
    },
    /// Requested custom asset ID was not found in the local registry.
    NotFound { category: AssetCategory, id: String },
    /// Category already reached `MAX_ASSETS_PER_CATEGORY`.
    LimitExceeded { category: AssetCategory, max: usize },
    /// Filesystem target was a symlink or escaped the expected asset directory.
    UnsafePath { path: PathBuf, reason: String },
    /// Persisted JSON schema `version` is not supported by this build.
    UnsupportedVersion {
        category: AssetCategory,
        version: u64,
    },
    /// Underlying filesystem I/O failed with context (`RULE-025`).
    Io { context: String, message: String },
}

impl AssetError {
    /// Constructs an `AssetError::Io` from a step label and `std::io::Error`.
    fn io(context: impl Into<String>, err: &std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId { id, reason } => {
                write!(f, "invalid asset id `{id}`: {reason}")
            }
            Self::ReservedId { category, id } => write!(
                f,
                "{} id `{id}` conflicts with a built-in preset name",
                category.as_str()
            ),
            Self::PayloadTooLarge {
                category,
                max_bytes,
                actual_bytes,
            } => write!(
                f,
                "{} payload size {actual_bytes} bytes exceeds maximum {max_bytes} bytes",
                category.as_str()
            ),
            Self::Validation { category, message } => {
                write!(f, "invalid {} asset: {message}", category.as_str())
            }
            Self::NotFound { category, id } => {
                write!(f, "custom {} `{id}` not found", category.as_str())
            }
            Self::LimitExceeded { category, max } => write!(
                f,
                "maximum of {max} custom {} assets reached",
                category.as_str()
            ),
            Self::UnsafePath { path, reason } => {
                write!(f, "unsafe asset path {}: {reason}", path.display())
            }
            Self::UnsupportedVersion { category, version } => write!(
                f,
                "unsupported {} asset schema version {version}",
                category.as_str()
            ),
            Self::Io { context, message } => write!(f, "asset I/O failed ({context}): {message}"),
        }
    }
}

impl std::error::Error for AssetError {}

/// Computes the canonical macOS Application Support directory for local custom assets under `home_dir`.
pub fn default_assets_dir(home_dir: &Path) -> PathBuf {
    home_dir.join(DEFAULT_ASSETS_DIR_RELATIVE_PATH)
}

/// Returns the legacy 1-release `owo-mux/assets` directory when `root_dir` is canonical and legacy is a real non-symlink directory.
fn legacy_assets_dir_if_present(root_dir: &Path) -> Option<PathBuf> {
    let legacy_dir = legacy_app_support_fallback_path(root_dir)?;
    let meta = fs::symlink_metadata(&legacy_dir).ok()?;
    (!meta.file_type().is_symlink() && meta.file_type().is_dir()).then_some(legacy_dir)
}

/// Strictly validates an asset slug matching `^[a-z0-9][a-z0-9_-]{0,47}$` with zero path traversal (`PROG-064`).
pub fn validate_asset_id(raw: &str) -> Result<String, AssetError> {
    if raw.is_empty() {
        return Err(AssetError::InvalidId {
            id: raw.to_string(),
            reason: "id must not be empty".into(),
        });
    }
    if raw.len() > MAX_ASSET_ID_LEN {
        return Err(AssetError::InvalidId {
            id: raw.to_string(),
            reason: format!("id length {} exceeds maximum {MAX_ASSET_ID_LEN}", raw.len()),
        });
    }
    let bytes = raw.as_bytes();
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err(AssetError::InvalidId {
            id: raw.to_string(),
            reason: "id must start with lowercase ASCII letter or digit [a-z0-9]".into(),
        });
    }
    if !bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err(AssetError::InvalidId {
            id: raw.to_string(),
            reason: "id may only contain [a-z0-9_-] (no uppercase, spaces, dots, or slashes)"
                .into(),
        });
    }
    Ok(raw.to_string())
}

/// Validates a custom palette slug, rejecting built-in `ThemePreset` names and aliases so bare IDs stay unambiguous.
pub fn validate_custom_palette_id(raw: &str) -> Result<String, AssetError> {
    let id = validate_asset_id(raw)?;
    if ThemePreset::parse(&id).is_ok() {
        return Err(AssetError::ReservedId {
            category: AssetCategory::Palette,
            id,
        });
    }
    Ok(id)
}

/// Validates a custom ambient slug, rejecting built-in `AmbientPreset` names so bare IDs stay unambiguous.
pub fn validate_custom_ambient_id(raw: &str) -> Result<String, AssetError> {
    let id = validate_asset_id(raw)?;
    let normalized = id.replace('-', "_");
    if AmbientPreset::from_slug(&normalized).is_some() {
        return Err(AssetError::ReservedId {
            category: AssetCategory::Ambient,
            id,
        });
    }
    Ok(id)
}

/// Validates a human-readable asset label or derives a clean title-cased default from `id` (`RULE-027`).
pub fn resolve_asset_label(
    category: AssetCategory,
    id: &str,
    raw_label: Option<&str>,
) -> Result<String, AssetError> {
    match raw_label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(label) => {
            let count = label.chars().count();
            if count > MAX_ASSET_LABEL_CHARS {
                return Err(AssetError::Validation {
                    category,
                    message: format!(
                        "label length {count} exceeds maximum {MAX_ASSET_LABEL_CHARS} characters"
                    ),
                });
            }
            if label.chars().any(char::is_control) {
                return Err(AssetError::Validation {
                    category,
                    message: "label must not contain control characters".into(),
                });
            }
            Ok(label.to_string())
        }
        None => Ok(default_label_from_slug(id)),
    }
}

/// Converts a validated lowercase slug (for example `sunset_tide`) into a display label (`Sunset Tide`).
pub fn default_label_from_slug(slug: &str) -> String {
    slug.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut word = first.to_uppercase().to_string();
                    word.push_str(chars.as_str());
                    word
                }
                None => String::new(),
            }
        })
        .collect::<Vec<String>>()
        .join(" ")
}

/// Validates that `path` is not a symbolic link before reading or removing it (`RULE-025`).
fn reject_if_symlink(path: &Path) -> Result<(), AssetError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(AssetError::UnsafePath {
            path: path.to_path_buf(),
            reason: "symbolic links are not allowed inside the local assets directory".into(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(AssetError::io(format!("stat {}", path.display()), &err)),
    }
}

/// Reads a bounded UTF-8 file after checking non-symlink metadata and `max_bytes` (`PROG-064`).
fn read_bounded_utf8_file(
    path: &Path,
    category: AssetCategory,
    max_bytes: usize,
) -> Result<String, AssetError> {
    reject_if_symlink(path)?;
    let meta = fs::metadata(path)
        .map_err(|err| AssetError::io(format!("stat {}", path.display()), &err))?;
    let actual_bytes = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if actual_bytes > max_bytes {
        return Err(AssetError::PayloadTooLarge {
            category,
            max_bytes,
            actual_bytes,
        });
    }
    let raw = fs::read_to_string(path)
        .map_err(|err| AssetError::io(format!("read {}", path.display()), &err))?;
    if raw.len() > max_bytes {
        return Err(AssetError::PayloadTooLarge {
            category,
            max_bytes,
            actual_bytes: raw.len(),
        });
    }
    Ok(raw)
}

/// Reads a bounded binary file after checking non-symlink metadata and `max_bytes` (`PROG-064`).
fn read_bounded_bytes_file(
    path: &Path,
    category: AssetCategory,
    max_bytes: usize,
) -> Result<Vec<u8>, AssetError> {
    reject_if_symlink(path)?;
    let meta = fs::metadata(path)
        .map_err(|err| AssetError::io(format!("stat {}", path.display()), &err))?;
    let actual_bytes = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if actual_bytes > max_bytes {
        return Err(AssetError::PayloadTooLarge {
            category,
            max_bytes,
            actual_bytes,
        });
    }
    let raw =
        fs::read(path).map_err(|err| AssetError::io(format!("read {}", path.display()), &err))?;
    if raw.len() > max_bytes {
        return Err(AssetError::PayloadTooLarge {
            category,
            max_bytes,
            actual_bytes: raw.len(),
        });
    }
    Ok(raw)
}

/// Persisted custom color palette stored at `assets/palettes/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomPaletteAsset {
    /// Validated lowercase slug matching `^[a-z0-9][a-z0-9_-]{0,47}$`.
    pub id: String,
    /// Human-readable display label shown on Settings theme swatches.
    pub label: String,
    /// Complete resolved 20-token RGB palette.
    pub colors: ThemeColors,
}

impl CustomPaletteAsset {
    /// Parses a `create_palette` JSON object accepting `id`, optional `label`, optional `base_preset`, and `colors` token map.
    pub fn from_create_json(value: &JsonValue) -> Result<Self, AssetError> {
        let Some(root) = value.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Palette,
                message: "palette specification must be a JSON object".into(),
            });
        };
        let raw_id =
            root.get("id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| AssetError::Validation {
                    category: AssetCategory::Palette,
                    message: "missing required string `id`".into(),
                })?;
        let id = validate_custom_palette_id(raw_id)?;
        let label = resolve_asset_label(
            AssetCategory::Palette,
            &id,
            root.get("label").and_then(JsonValue::as_str),
        )?;
        let base_preset = match root.get("base_preset") {
            None | Some(JsonValue::Null) => ThemePreset::default(),
            Some(JsonValue::String(raw_base)) => {
                ThemePreset::parse(raw_base).map_err(|err| AssetError::Validation {
                    category: AssetCategory::Palette,
                    message: err.to_string(),
                })?
            }
            Some(_) => {
                return Err(AssetError::Validation {
                    category: AssetCategory::Palette,
                    message: "`base_preset` must be a string or null".into(),
                });
            }
        };
        let mut colors = ThemeColors::from_preset(base_preset);
        let raw_colors = root
            .get("colors")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Palette,
                message: "missing required object `colors`".into(),
            })?;
        if raw_colors.is_empty() {
            return Err(AssetError::Validation {
                category: AssetCategory::Palette,
                message: "`colors` object must specify at least one #RRGGBB token".into(),
            });
        }
        for (token, token_value) in raw_colors {
            let Some(hex_str) = token_value.as_str() else {
                return Err(AssetError::Validation {
                    category: AssetCategory::Palette,
                    message: format!("color token `{token}` must be a #RRGGBB string"),
                });
            };
            let rgb = parse_hex_rgb_color(hex_str).ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Palette,
                message: format!(
                    "invalid color `{hex_str}` for token `{token}` (expected #RRGGBB)"
                ),
            })?;
            if !colors.set_token(token, rgb) {
                return Err(AssetError::Validation {
                    category: AssetCategory::Palette,
                    message: format!("unknown theme color token `{token}`"),
                });
            }
        }
        Ok(Self { id, label, colors })
    }

    /// Serializes this palette as a `JsonValue` object suitable for MCP/CLI responses and disk persistence.
    pub fn to_json(&self) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert(
            "version".into(),
            JsonValue::Integer(i64::from(ASSET_SCHEMA_VERSION)),
        );
        root.insert("id".into(), JsonValue::String(self.id.clone()));
        root.insert("label".into(), JsonValue::String(self.label.clone()));
        root.insert("colors".into(), self.colors.to_json());
        JsonValue::Object(root)
    }

    /// Serializes this palette into compact RFC 8259 JSON with a trailing newline.
    pub fn to_json_string(&self) -> String {
        let mut text = self.to_json().to_json_string();
        text.push('\n');
        text
    }

    /// Parses and validates a persisted `assets/palettes/<id>.json` document.
    pub fn parse_json(input: &str) -> Result<Self, AssetError> {
        if input.len() > MAX_PALETTE_JSON_BYTES {
            return Err(AssetError::PayloadTooLarge {
                category: AssetCategory::Palette,
                max_bytes: MAX_PALETTE_JSON_BYTES,
                actual_bytes: input.len(),
            });
        }
        let parsed = parse_json(input).map_err(|err| AssetError::Validation {
            category: AssetCategory::Palette,
            message: err.to_string(),
        })?;
        let Some(root) = parsed.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Palette,
                message: "root value must be a JSON object".into(),
            });
        };
        let version = root
            .get("version")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Palette,
                message: "missing or invalid integer `version`".into(),
            })?;
        if version != u64::from(ASSET_SCHEMA_VERSION) {
            return Err(AssetError::UnsupportedVersion {
                category: AssetCategory::Palette,
                version,
            });
        }
        Self::from_create_json(&parsed)
    }

    /// Loads and validates a palette JSON file from disk.
    pub fn load_from_path(path: &Path) -> Result<Self, AssetError> {
        let raw = read_bounded_utf8_file(path, AssetCategory::Palette, MAX_PALETTE_JSON_BYTES)?;
        Self::parse_json(&raw)
    }
}

/// Compares two `f32` values by normalized IEEE-754 bits (`-0.0 == +0.0`) so validated finite ambient specs satisfy `Eq`.
#[inline]
fn f32_canonical_eq(a: f32, b: f32) -> bool {
    let ab = if a == 0.0 {
        0.0f32.to_bits()
    } else {
        a.to_bits()
    };
    let bb = if b == 0.0 {
        0.0f32.to_bits()
    } else {
        b.to_bits()
    };
    ab == bb
}

/// Vertical background gradient color stop in a declarative custom ambient spec.
#[derive(Debug, Clone, Copy)]
pub struct AmbientGradientStop {
    /// Normalized vertical position in `[0.0, 1.0]` (`0.0` top edge, `1.0` bottom edge).
    pub pos: f32,
    /// 24-bit `0xRRGGBB` RGB stop color.
    pub color: u32,
}

impl PartialEq for AmbientGradientStop {
    fn eq(&self, other: &Self) -> bool {
        f32_canonical_eq(self.pos, other.pos) && self.color == other.color
    }
}

impl Eq for AmbientGradientStop {}

/// Procedural layer type rendered over the custom ambient background gradient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmbientLayerKind {
    /// Glowing iridescent horizontal wave ribbon.
    Wave,
    /// Soft multi-frequency drifting nebula interference cloud.
    Nebula,
    /// Shimmering top-weighted underwater caustic light rays.
    Caustic,
}

impl AmbientLayerKind {
    /// Canonical lowercase wire string persisted in ambient JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wave => "wave",
            Self::Nebula => "nebula",
            Self::Caustic => "caustic",
        }
    }

    /// Parses a case-insensitive layer kind string (`wave`, `nebula`, or `caustic`).
    pub fn parse(raw: &str) -> Result<Self, AssetError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wave" => Ok(Self::Wave),
            "nebula" => Ok(Self::Nebula),
            "caustic" => Ok(Self::Caustic),
            _ => Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!("unknown layer kind `{raw}` (expected wave, nebula, or caustic)"),
            }),
        }
    }
}

/// One declarative wave, nebula, or caustic shader layer in a custom ambient spec.
#[derive(Debug, Clone, Copy)]
pub struct AmbientLayerSpec {
    /// Procedural synthesis mode for this layer.
    pub kind: AmbientLayerKind,
    /// 24-bit `0xRRGGBB` RGB tint color.
    pub color: u32,
    /// Additive/blend intensity in `[0.0, 1.5]`.
    pub opacity: f32,
    /// Spatial wave frequency multiplier in `[0.2, 24.0]`.
    pub frequency: f32,
    /// Vertical displacement or modulation amplitude in `[0.0, 1.0]`.
    pub amplitude: f32,
    /// Temporal phase speed multiplier in `[-8.0, 8.0]`.
    pub speed: f32,
    /// Vertical center anchor in `[0.0, 1.0]`.
    pub y_center: f32,
    /// Ribbon falloff sharpness in `[0.5, 80.0]`.
    pub sharpness: f32,
    /// Static initial phase offset in radians.
    pub phase: f32,
}

impl PartialEq for AmbientLayerSpec {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.color == other.color
            && f32_canonical_eq(self.opacity, other.opacity)
            && f32_canonical_eq(self.frequency, other.frequency)
            && f32_canonical_eq(self.amplitude, other.amplitude)
            && f32_canonical_eq(self.speed, other.speed)
            && f32_canonical_eq(self.y_center, other.y_center)
            && f32_canonical_eq(self.sharpness, other.sharpness)
            && f32_canonical_eq(self.phase, other.phase)
    }
}

impl Eq for AmbientLayerSpec {}

/// Motion archetype for a group of animated particles/sprites in a custom ambient spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmbientParticleMotion {
    /// Gentle horizontal drifting glowing motes/stars with subtle twinkle.
    Drift,
    /// Horizontally swimming bobbing capsule/fish sprites with directional tail accents.
    Swim,
    /// Rising floating bubbles/sparks wrapping smoothly from bottom to top with gentle sway.
    Float,
}

impl AmbientParticleMotion {
    /// Canonical lowercase wire string persisted in ambient JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Drift => "drift",
            Self::Swim => "swim",
            Self::Float => "float",
        }
    }

    /// Parses a case-insensitive particle motion mode (`drift`, `swim`, or `float`).
    pub fn parse(raw: &str) -> Result<Self, AssetError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "drift" => Ok(Self::Drift),
            "swim" => Ok(Self::Swim),
            "float" => Ok(Self::Float),
            _ => Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!(
                    "unknown particle motion `{raw}` (expected drift, swim, or float)"
                ),
            }),
        }
    }
}

/// Declarative group of deterministic animated particles or swimming sprites in a custom ambient spec.
#[derive(Debug, Clone, Copy)]
pub struct AmbientParticleGroupSpec {
    /// Motion and shape archetype (`drift`, `swim`, `float`).
    pub motion: AmbientParticleMotion,
    /// 24-bit `0xRRGGBB` RGB particle tint.
    pub color: u32,
    /// Number of deterministic particles generated for this group (`1..=32`).
    pub count: usize,
    /// Characteristic particle radius in normalized vertical coordinates (`0.01..=0.35`).
    pub size: f32,
    /// Motion speed scalar (`0.05..=4.0`).
    pub speed: f32,
    /// Particle visibility/glow weight (`0.05..=1.5`).
    pub opacity: f32,
    /// Horizontal travel direction (`>= 0.0` moves right, `< 0.0` moves left).
    pub direction: f32,
    /// Deterministic PRNG seed laying out particle positions and phase offsets.
    pub seed: u64,
}

impl PartialEq for AmbientParticleGroupSpec {
    fn eq(&self, other: &Self) -> bool {
        self.motion == other.motion
            && self.color == other.color
            && self.count == other.count
            && f32_canonical_eq(self.size, other.size)
            && f32_canonical_eq(self.speed, other.speed)
            && f32_canonical_eq(self.opacity, other.opacity)
            && f32_canonical_eq(self.direction, other.direction)
            && self.seed == other.seed
    }
}

impl Eq for AmbientParticleGroupSpec {}

/// Periodic highlight event archetype rendered over a custom ambient bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmbientEventKind {
    /// Shooting-star / comet diagonal luminous streak with head glow and fading tail.
    Streak,
    /// Expanding/rising cluster burst of glowing motes anchored along the bar.
    Burst,
}

impl AmbientEventKind {
    /// Canonical lowercase wire string persisted in ambient JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Streak => "streak",
            Self::Burst => "burst",
        }
    }

    /// Parses a case-insensitive periodic event kind (`streak` or `burst`).
    pub fn parse(raw: &str) -> Result<Self, AssetError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "streak" => Ok(Self::Streak),
            "burst" => Ok(Self::Burst),
            _ => Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!("unknown event kind `{raw}` (expected streak or burst)"),
            }),
        }
    }
}

/// Declarative periodic highlight event (comet streak or glowing burst) in a custom ambient spec.
#[derive(Debug, Clone, Copy)]
pub struct AmbientPeriodicEventSpec {
    /// Event visual archetype (`streak` or `burst`).
    pub kind: AmbientEventKind,
    /// 24-bit `0xRRGGBB` RGB accent color.
    pub color: u32,
    /// Repeat period in milliseconds (`1_000..=300_000`).
    pub period_ms: u64,
    /// Active visible duration in milliseconds (`200..=period_ms`).
    pub duration_ms: u64,
    /// Initial phase offset in milliseconds within the repeat period.
    pub offset_ms: u64,
    /// Luminous intensity multiplier (`0.1..=2.0`).
    pub intensity: f32,
    /// Characteristic streak/burst feature size (`0.01..=0.25`).
    pub size: f32,
}

impl PartialEq for AmbientPeriodicEventSpec {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.color == other.color
            && self.period_ms == other.period_ms
            && self.duration_ms == other.duration_ms
            && self.offset_ms == other.offset_ms
            && f32_canonical_eq(self.intensity, other.intensity)
            && f32_canonical_eq(self.size, other.size)
    }
}

impl Eq for AmbientPeriodicEventSpec {}

/// Complete validated declarative procedural ambient specification stored at `assets/ambients/<id>.json`.
#[derive(Debug, Clone)]
pub struct CustomAmbientSpec {
    /// Validated lowercase slug matching `^[a-z0-9][a-z0-9_-]{0,47}$`.
    pub id: String,
    /// Human-readable display label shown in the Ambient style popover and Settings picker.
    pub label: String,
    /// Global animation speed multiplier (`0.1..=4.0`, default `1.0`).
    pub speed: f32,
    /// Sorted vertical background gradient stops (`1..=8`).
    pub gradient: Vec<AmbientGradientStop>,
    /// Optional procedural wave/nebula/caustic layers (`0..=8`).
    pub layers: Vec<AmbientLayerSpec>,
    /// Optional animated particle/sprite groups (`0..=8`).
    pub particles: Vec<AmbientParticleGroupSpec>,
    /// Optional periodic highlight events (`0..=4`).
    pub events: Vec<AmbientPeriodicEventSpec>,
}

impl PartialEq for CustomAmbientSpec {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.label == other.label
            && f32_canonical_eq(self.speed, other.speed)
            && self.gradient == other.gradient
            && self.layers == other.layers
            && self.particles == other.particles
            && self.events == other.events
    }
}

impl Eq for CustomAmbientSpec {}

impl CustomAmbientSpec {
    /// Validates every field, sort invariant, and bound on `self` before saving or rendering (`PROG-064`).
    pub fn validate(&mut self) -> Result<(), AssetError> {
        let _ = validate_custom_ambient_id(&self.id)?;
        self.label = resolve_asset_label(AssetCategory::Ambient, &self.id, Some(&self.label))?;
        if !self.speed.is_finite() || !(0.1..=4.0).contains(&self.speed) {
            return Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!(
                    "`speed` must be finite within 0.1..=4.0, got {}",
                    self.speed
                ),
            });
        }
        if self.gradient.is_empty() || self.gradient.len() > MAX_AMBIENT_GRADIENT_STOPS {
            return Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!("`gradient` must contain 1..={MAX_AMBIENT_GRADIENT_STOPS} stops"),
            });
        }
        for stop in &mut self.gradient {
            if !stop.pos.is_finite() || !(0.0..=1.0).contains(&stop.pos) {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: format!(
                        "gradient stop `pos` must be within 0.0..=1.0, got {}",
                        stop.pos
                    ),
                });
            }
            stop.color &= 0x00FF_FFFF;
        }
        self.gradient.sort_by(|a, b| a.pos.total_cmp(&b.pos));

        if self.layers.len() > MAX_AMBIENT_WAVE_LAYERS {
            return Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!(
                    "`layers` length {} exceeds maximum {MAX_AMBIENT_WAVE_LAYERS}",
                    self.layers.len()
                ),
            });
        }
        for layer in &mut self.layers {
            validate_finite_range("layer.opacity", layer.opacity, 0.0, 1.5)?;
            validate_finite_range("layer.frequency", layer.frequency, 0.2, 24.0)?;
            validate_finite_range("layer.amplitude", layer.amplitude, 0.0, 1.0)?;
            validate_finite_range("layer.speed", layer.speed, -8.0, 8.0)?;
            validate_finite_range("layer.y_center", layer.y_center, 0.0, 1.0)?;
            validate_finite_range("layer.sharpness", layer.sharpness, 0.5, 80.0)?;
            validate_finite_range("layer.phase", layer.phase, -1000.0, 1000.0)?;
            layer.color &= 0x00FF_FFFF;
        }

        if self.particles.len() > MAX_AMBIENT_PARTICLE_GROUPS {
            return Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!(
                    "`particles` length {} exceeds maximum {MAX_AMBIENT_PARTICLE_GROUPS}",
                    self.particles.len()
                ),
            });
        }
        for group in &mut self.particles {
            if group.count == 0 || group.count > MAX_AMBIENT_PARTICLES_PER_GROUP {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: format!(
                        "particle group `count` must be 1..={MAX_AMBIENT_PARTICLES_PER_GROUP}, got {}",
                        group.count
                    ),
                });
            }
            validate_finite_range("particle.size", group.size, 0.01, 0.35)?;
            validate_finite_range("particle.speed", group.speed, 0.05, 4.0)?;
            validate_finite_range("particle.opacity", group.opacity, 0.05, 1.5)?;
            if !group.direction.is_finite() {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: "particle `direction` must be finite".into(),
                });
            }
            group.direction = if group.direction < 0.0 { -1.0 } else { 1.0 };
            group.color &= 0x00FF_FFFF;
        }

        if self.events.len() > MAX_AMBIENT_PERIODIC_EVENTS {
            return Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!(
                    "`events` length {} exceeds maximum {MAX_AMBIENT_PERIODIC_EVENTS}",
                    self.events.len()
                ),
            });
        }
        for event in &mut self.events {
            if !(MIN_AMBIENT_EVENT_PERIOD_MS..=MAX_AMBIENT_EVENT_PERIOD_MS)
                .contains(&event.period_ms)
            {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: format!(
                        "event `period_ms` must be {MIN_AMBIENT_EVENT_PERIOD_MS}..={MAX_AMBIENT_EVENT_PERIOD_MS}, got {}",
                        event.period_ms
                    ),
                });
            }
            if event.duration_ms < MIN_AMBIENT_EVENT_DURATION_MS
                || event.duration_ms > event.period_ms
            {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: format!(
                        "event `duration_ms` must be {MIN_AMBIENT_EVENT_DURATION_MS}..={} (period_ms), got {}",
                        event.period_ms, event.duration_ms
                    ),
                });
            }
            validate_finite_range("event.intensity", event.intensity, 0.1, 2.0)?;
            validate_finite_range("event.size", event.size, 0.01, 0.25)?;
            event.offset_ms %= event.period_ms;
            event.color &= 0x00FF_FFFF;
        }
        Ok(())
    }

    /// Parses and validates a `create_ambient` JSON object.
    pub fn from_create_json(value: &JsonValue) -> Result<Self, AssetError> {
        let Some(root) = value.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: "ambient specification must be a JSON object".into(),
            });
        };
        let raw_id =
            root.get("id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: "missing required string `id`".into(),
                })?;
        let id = validate_custom_ambient_id(raw_id)?;
        let label = resolve_asset_label(
            AssetCategory::Ambient,
            &id,
            root.get("label").and_then(JsonValue::as_str),
        )?;
        let speed = parse_optional_f32(root, "speed", 1.0)?;

        let raw_gradient = root
            .get("gradient")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Ambient,
                message: "missing required array `gradient`".into(),
            })?;
        let mut gradient = Vec::with_capacity(raw_gradient.len());
        for item in raw_gradient {
            let Some(obj) = item.as_object() else {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: "each gradient stop must be a JSON object".into(),
                });
            };
            let pos = parse_required_f32(obj, "pos")?;
            let color = parse_required_hex_color(obj, "color", AssetCategory::Ambient)?;
            gradient.push(AmbientGradientStop { pos, color });
        }

        let mut layers = Vec::new();
        if let Some(raw_layers) = root.get("layers")
            && !matches!(raw_layers, JsonValue::Null)
        {
            let Some(arr) = raw_layers.as_array() else {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: "`layers` must be an array".into(),
                });
            };
            for item in arr {
                let Some(obj) = item.as_object() else {
                    return Err(AssetError::Validation {
                        category: AssetCategory::Ambient,
                        message: "each layer must be a JSON object".into(),
                    });
                };
                let kind_raw = obj
                    .get("kind")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("wave");
                let kind = AmbientLayerKind::parse(kind_raw)?;
                let color = parse_required_hex_color(obj, "color", AssetCategory::Ambient)?;
                layers.push(AmbientLayerSpec {
                    kind,
                    color,
                    opacity: parse_optional_f32(obj, "opacity", 0.4)?,
                    frequency: parse_optional_f32(obj, "frequency", 3.5)?,
                    amplitude: parse_optional_f32(obj, "amplitude", 0.2)?,
                    speed: parse_optional_f32(obj, "speed", 0.6)?,
                    y_center: parse_optional_f32(obj, "y_center", 0.5)?,
                    sharpness: parse_optional_f32(obj, "sharpness", 20.0)?,
                    phase: parse_optional_f32(obj, "phase", 0.0)?,
                });
            }
        }

        let mut particles = Vec::new();
        if let Some(raw_particles) = root.get("particles")
            && !matches!(raw_particles, JsonValue::Null)
        {
            let Some(arr) = raw_particles.as_array() else {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: "`particles` must be an array".into(),
                });
            };
            for (idx, item) in arr.iter().enumerate() {
                let Some(obj) = item.as_object() else {
                    return Err(AssetError::Validation {
                        category: AssetCategory::Ambient,
                        message: "each particle group must be a JSON object".into(),
                    });
                };
                let motion_raw = obj
                    .get("motion")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("drift");
                let motion = AmbientParticleMotion::parse(motion_raw)?;
                let color = parse_required_hex_color(obj, "color", AssetCategory::Ambient)?;
                let count = match obj.get("count") {
                    None | Some(JsonValue::Null) => 8,
                    Some(v) => v
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| AssetError::Validation {
                            category: AssetCategory::Ambient,
                            message: "particle `count` must be a positive integer".into(),
                        })?,
                };
                let seed = match obj.get("seed") {
                    None | Some(JsonValue::Null) => (idx as u64).wrapping_add(1),
                    Some(v) => v.as_u64().ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Ambient,
                        message: "particle `seed` must be a non-negative integer".into(),
                    })?,
                };
                particles.push(AmbientParticleGroupSpec {
                    motion,
                    color,
                    count,
                    size: parse_optional_f32(obj, "size", 0.05)?,
                    speed: parse_optional_f32(obj, "speed", 0.4)?,
                    opacity: parse_optional_f32(obj, "opacity", 0.8)?,
                    direction: parse_optional_f32(obj, "direction", 1.0)?,
                    seed,
                });
            }
        }

        let mut events = Vec::new();
        if let Some(raw_events) = root.get("events")
            && !matches!(raw_events, JsonValue::Null)
        {
            let Some(arr) = raw_events.as_array() else {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: "`events` must be an array".into(),
                });
            };
            for item in arr {
                let Some(obj) = item.as_object() else {
                    return Err(AssetError::Validation {
                        category: AssetCategory::Ambient,
                        message: "each event must be a JSON object".into(),
                    });
                };
                let kind_raw = obj
                    .get("kind")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("streak");
                let kind = AmbientEventKind::parse(kind_raw)?;
                let color = parse_required_hex_color(obj, "color", AssetCategory::Ambient)?;
                let period_ms = match obj.get("period_ms") {
                    None | Some(JsonValue::Null) => 10_000,
                    Some(v) => v.as_u64().ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Ambient,
                        message: "event `period_ms` must be a positive integer".into(),
                    })?,
                };
                let duration_ms = match obj.get("duration_ms") {
                    None | Some(JsonValue::Null) => 2_500,
                    Some(v) => v.as_u64().ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Ambient,
                        message: "event `duration_ms` must be a positive integer".into(),
                    })?,
                };
                let offset_ms = match obj.get("offset_ms") {
                    None | Some(JsonValue::Null) => 1_000,
                    Some(v) => v.as_u64().ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Ambient,
                        message: "event `offset_ms` must be a non-negative integer".into(),
                    })?,
                };
                events.push(AmbientPeriodicEventSpec {
                    kind,
                    color,
                    period_ms,
                    duration_ms,
                    offset_ms,
                    intensity: parse_optional_f32(obj, "intensity", 0.9)?,
                    size: parse_optional_f32(obj, "size", 0.04)?,
                });
            }
        }

        let mut spec = Self {
            id,
            label,
            speed,
            gradient,
            layers,
            particles,
            events,
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Serializes this ambient spec as a `JsonValue` object for persistence and MCP/CLI output.
    pub fn to_json(&self) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert(
            "version".into(),
            JsonValue::Integer(i64::from(ASSET_SCHEMA_VERSION)),
        );
        root.insert("id".into(), JsonValue::String(self.id.clone()));
        root.insert("label".into(), JsonValue::String(self.label.clone()));
        root.insert("speed".into(), JsonValue::Float(f64::from(self.speed)));

        let gradient = self
            .gradient
            .iter()
            .map(|stop| {
                let mut m = BTreeMap::new();
                m.insert("pos".into(), JsonValue::Float(f64::from(stop.pos)));
                m.insert(
                    "color".into(),
                    JsonValue::String(format_hex_rgb_color(stop.color)),
                );
                JsonValue::Object(m)
            })
            .collect();
        root.insert("gradient".into(), JsonValue::Array(gradient));

        let layers = self
            .layers
            .iter()
            .map(|layer| {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), JsonValue::String(layer.kind.as_str().into()));
                m.insert(
                    "color".into(),
                    JsonValue::String(format_hex_rgb_color(layer.color)),
                );
                m.insert("opacity".into(), JsonValue::Float(f64::from(layer.opacity)));
                m.insert(
                    "frequency".into(),
                    JsonValue::Float(f64::from(layer.frequency)),
                );
                m.insert(
                    "amplitude".into(),
                    JsonValue::Float(f64::from(layer.amplitude)),
                );
                m.insert("speed".into(), JsonValue::Float(f64::from(layer.speed)));
                m.insert(
                    "y_center".into(),
                    JsonValue::Float(f64::from(layer.y_center)),
                );
                m.insert(
                    "sharpness".into(),
                    JsonValue::Float(f64::from(layer.sharpness)),
                );
                m.insert("phase".into(), JsonValue::Float(f64::from(layer.phase)));
                JsonValue::Object(m)
            })
            .collect();
        root.insert("layers".into(), JsonValue::Array(layers));

        let particles = self
            .particles
            .iter()
            .map(|group| {
                let mut m = BTreeMap::new();
                m.insert(
                    "motion".into(),
                    JsonValue::String(group.motion.as_str().into()),
                );
                m.insert(
                    "color".into(),
                    JsonValue::String(format_hex_rgb_color(group.color)),
                );
                m.insert("count".into(), JsonValue::Integer(group.count as i64));
                m.insert("size".into(), JsonValue::Float(f64::from(group.size)));
                m.insert("speed".into(), JsonValue::Float(f64::from(group.speed)));
                m.insert("opacity".into(), JsonValue::Float(f64::from(group.opacity)));
                m.insert(
                    "direction".into(),
                    JsonValue::Float(f64::from(group.direction)),
                );
                m.insert("seed".into(), JsonValue::Integer(group.seed as i64));
                JsonValue::Object(m)
            })
            .collect();
        root.insert("particles".into(), JsonValue::Array(particles));

        let events = self
            .events
            .iter()
            .map(|event| {
                let mut m = BTreeMap::new();
                m.insert("kind".into(), JsonValue::String(event.kind.as_str().into()));
                m.insert(
                    "color".into(),
                    JsonValue::String(format_hex_rgb_color(event.color)),
                );
                m.insert(
                    "period_ms".into(),
                    JsonValue::Integer(event.period_ms as i64),
                );
                m.insert(
                    "duration_ms".into(),
                    JsonValue::Integer(event.duration_ms as i64),
                );
                m.insert(
                    "offset_ms".into(),
                    JsonValue::Integer(event.offset_ms as i64),
                );
                m.insert(
                    "intensity".into(),
                    JsonValue::Float(f64::from(event.intensity)),
                );
                m.insert("size".into(), JsonValue::Float(f64::from(event.size)));
                JsonValue::Object(m)
            })
            .collect();
        root.insert("events".into(), JsonValue::Array(events));

        JsonValue::Object(root)
    }

    /// Serializes this ambient spec into compact RFC 8259 JSON with a trailing newline.
    pub fn to_json_string(&self) -> String {
        let mut text = self.to_json().to_json_string();
        text.push('\n');
        text
    }

    /// Parses and validates a persisted `assets/ambients/<id>.json` document.
    pub fn parse_json(input: &str) -> Result<Self, AssetError> {
        if input.len() > MAX_AMBIENT_JSON_BYTES {
            return Err(AssetError::PayloadTooLarge {
                category: AssetCategory::Ambient,
                max_bytes: MAX_AMBIENT_JSON_BYTES,
                actual_bytes: input.len(),
            });
        }
        let parsed = parse_json(input).map_err(|err| AssetError::Validation {
            category: AssetCategory::Ambient,
            message: err.to_string(),
        })?;
        let Some(root) = parsed.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Ambient,
                message: "root value must be a JSON object".into(),
            });
        };
        let version = root
            .get("version")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Ambient,
                message: "missing or invalid integer `version`".into(),
            })?;
        if version != u64::from(ASSET_SCHEMA_VERSION) {
            return Err(AssetError::UnsupportedVersion {
                category: AssetCategory::Ambient,
                version,
            });
        }
        Self::from_create_json(&parsed)
    }

    /// Loads and validates a custom ambient JSON file from disk.
    pub fn load_from_path(path: &Path) -> Result<Self, AssetError> {
        let raw = read_bounded_utf8_file(path, AssetCategory::Ambient, MAX_AMBIENT_JSON_BYTES)?;
        Self::parse_json(&raw)
    }
}

/// Validates a finite `f32` parameter within `[min, max]` for custom ambient specs (`PROG-064`).
fn validate_finite_range(name: &str, value: f32, min: f32, max: f32) -> Result<(), AssetError> {
    if !value.is_finite() || value < min || value > max {
        return Err(AssetError::Validation {
            category: AssetCategory::Ambient,
            message: format!("`{name}` must be finite within {min}..={max}, got {value}"),
        });
    }
    Ok(())
}

/// Parses a required finite `f32` field from a JSON object.
fn parse_required_f32(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<f32, AssetError> {
    let raw = obj
        .get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| AssetError::Validation {
            category: AssetCategory::Ambient,
            message: format!("missing or invalid numeric `{key}`"),
        })?;
    let val = raw as f32;
    if !val.is_finite() {
        return Err(AssetError::Validation {
            category: AssetCategory::Ambient,
            message: format!("`{key}` must be finite"),
        });
    }
    Ok(val)
}

/// Parses an optional finite `f32` field from a JSON object, returning `default` when omitted or `null`.
fn parse_optional_f32(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    default: f32,
) -> Result<f32, AssetError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(v) => {
            let raw = v.as_f64().ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Ambient,
                message: format!("`{key}` must be a finite number"),
            })?;
            let val = raw as f32;
            if !val.is_finite() {
                return Err(AssetError::Validation {
                    category: AssetCategory::Ambient,
                    message: format!("`{key}` must be finite"),
                });
            }
            Ok(val)
        }
    }
}

/// Parses a required `#RRGGBB` hex string field from a JSON object (`RULE-027`).
fn parse_required_hex_color(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    category: AssetCategory,
) -> Result<u32, AssetError> {
    let raw = obj
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| AssetError::Validation {
            category,
            message: format!("missing required #RRGGBB string `{key}`"),
        })?;
    parse_hex_rgb_color(raw).ok_or_else(|| AssetError::Validation {
        category,
        message: format!("invalid color `{raw}` for `{key}` (expected #RRGGBB)"),
    })
}

/// Animation state slot for a multi-state custom Buddy character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CustomBuddyState {
    /// Stopped / calm idle pose (`BuddyPose::Snoozing`).
    Idle,
    /// Active running / coding pose (`BuddyPose::Typing`).
    Working,
    /// Needs user attention pose (`BuddyPose::Waving`).
    Attention,
    /// Error / alarmed pose (`BuddyPose::Alarmed`).
    Error,
}

impl CustomBuddyState {
    /// Canonical ordered list of all 4 custom Buddy animation states.
    pub const ALL: [Self; 4] = [Self::Idle, Self::Working, Self::Attention, Self::Error];

    /// Canonical lowercase wire name used in `manifest.json`, frame filenames, and MCP payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Attention => "attention",
            Self::Error => "error",
        }
    }

    /// Parses a case-insensitive state name (`idle`, `working`, `attention`, or `error`).
    pub fn parse(raw: &str) -> Result<Self, AssetError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "idle" | "snoozing" | "stopped" => Ok(Self::Idle),
            "working" | "typing" | "running" => Ok(Self::Working),
            "attention" | "waving" | "needs_attention" => Ok(Self::Attention),
            "error" | "alarmed" => Ok(Self::Error),
            _ => Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: format!(
                    "unknown buddy frame state `{raw}` (expected idle, working, attention, or error)"
                ),
            }),
        }
    }
}

/// Caller-supplied frame input accepted by `create_buddy_sprite` (compact pixel-grid, raw RGBA, or PNG).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomBuddyFrameInput {
    /// Compact ASCII/char pixel-art grid where each single-character key maps to `#RRGGBB` or `#RRGGBBAA`.
    PixelGrid {
        /// Map from single-character pixel glyph to `#RRGGBB` or `#RRGGBBAA` hex color.
        palette: BTreeMap<String, String>,
        /// Equal-width character rows (`1..=64` chars wide, `1..=64` rows tall).
        rows: Vec<String>,
    },
    /// Tightly packed RGBA8 pixel bytes (`width * height * 4`).
    Rgba {
        /// Frame width in pixels (`1..=128`).
        width: u32,
        /// Frame height in pixels (`1..=128`).
        height: u32,
        /// Raw RGBA8 byte buffer.
        rgba: Vec<u8>,
    },
    /// Encoded PNG image bytes validated via PNG signature and `IHDR` dimensions (`1..=128`).
    Png {
        /// Raw PNG bytes.
        bytes: Vec<u8>,
    },
}

impl CustomBuddyFrameInput {
    /// Parses a single frame input JSON object (`pixel_grid`, `rgba`, or `png` format).
    pub fn from_json(value: &JsonValue) -> Result<Self, AssetError> {
        let Some(obj) = value.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "each buddy frame must be a JSON object".into(),
            });
        };
        let explicit_format = obj.get("format").and_then(JsonValue::as_str);
        let inferred_format = match explicit_format {
            Some(fmt) => fmt.trim().to_ascii_lowercase(),
            None if obj.contains_key("rows") => "pixel_grid".into(),
            None if obj.contains_key("png_base64") => "png".into(),
            None if obj.contains_key("rgba_base64") => "rgba".into(),
            None => {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: "frame must specify `format` (pixel_grid, rgba, or png) or matching payload fields".into(),
                });
            }
        };

        match inferred_format.as_str() {
            "pixel_grid" => {
                let raw_palette = obj
                    .get("palette")
                    .and_then(JsonValue::as_object)
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "pixel_grid frame requires `palette` object".into(),
                    })?;
                let mut palette = BTreeMap::new();
                for (k, v) in raw_palette {
                    if matches!(v, JsonValue::Null) {
                        palette.insert(k.clone(), "#00000000".to_string());
                        continue;
                    }
                    let Some(color_str) = v.as_str() else {
                        return Err(AssetError::Validation {
                            category: AssetCategory::Buddy,
                            message: format!(
                                "pixel_grid palette entry `{k}` must be a hex color string or null"
                            ),
                        });
                    };
                    palette.insert(k.clone(), color_str.to_string());
                }
                let raw_rows = obj
                    .get("rows")
                    .and_then(JsonValue::as_array)
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "pixel_grid frame requires `rows` array of strings".into(),
                    })?;
                let mut rows = Vec::with_capacity(raw_rows.len());
                for row in raw_rows {
                    let Some(row_str) = row.as_str() else {
                        return Err(AssetError::Validation {
                            category: AssetCategory::Buddy,
                            message: "pixel_grid `rows` entries must be strings".into(),
                        });
                    };
                    rows.push(row_str.to_string());
                }
                Ok(Self::PixelGrid { palette, rows })
            }
            "rgba" => {
                let width = obj
                    .get("width")
                    .and_then(JsonValue::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "rgba frame requires positive integer `width`".into(),
                    })?;
                let height = obj
                    .get("height")
                    .and_then(JsonValue::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "rgba frame requires positive integer `height`".into(),
                    })?;
                let b64 = obj
                    .get("rgba_base64")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "rgba frame requires string `rgba_base64`".into(),
                    })?;
                let rgba = decode_base64_bounded(b64, MAX_BUDDY_FRAME_FILE_BYTES, true).map_err(
                    |message| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message,
                    },
                )?;
                Ok(Self::Rgba {
                    width,
                    height,
                    rgba,
                })
            }
            "png" => {
                let b64 = obj
                    .get("png_base64")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "png frame requires string `png_base64`".into(),
                    })?;
                let bytes = decode_base64_bounded(b64, MAX_BUDDY_FRAME_FILE_BYTES, true).map_err(
                    |message| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message,
                    },
                )?;
                Ok(Self::Png { bytes })
            }
            other => Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: format!(
                    "unsupported frame format `{other}` (expected pixel_grid, rgba, or png)"
                ),
            }),
        }
    }

    /// Validates and converts this frame input into normalized stored frame data (`Rgba` or `Png`).
    pub fn into_validated_data(self) -> Result<CustomBuddyFrameData, AssetError> {
        match self {
            Self::PixelGrid { palette, rows } => {
                let (width, height, rgba) = decode_pixel_grid(&palette, &rows)?;
                Ok(CustomBuddyFrameData::Rgba {
                    width,
                    height,
                    rgba,
                })
            }
            Self::Rgba {
                width,
                height,
                rgba,
            } => {
                validate_rgba_frame(width, height, &rgba)?;
                Ok(CustomBuddyFrameData::Rgba {
                    width,
                    height,
                    rgba,
                })
            }
            Self::Png { bytes } => {
                let (width, height) = validate_png_header(&bytes)?;
                Ok(CustomBuddyFrameData::Png {
                    width,
                    height,
                    bytes,
                })
            }
        }
    }

    /// Serializes this frame input back to JSON for control socket proxying.
    pub fn to_json(&self) -> JsonValue {
        let mut obj = BTreeMap::new();
        match self {
            Self::PixelGrid { palette, rows } => {
                obj.insert("format".into(), JsonValue::String("pixel_grid".into()));
                let pal = palette
                    .iter()
                    .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                    .collect();
                obj.insert("palette".into(), JsonValue::Object(pal));
                obj.insert(
                    "rows".into(),
                    JsonValue::Array(rows.iter().cloned().map(JsonValue::String).collect()),
                );
            }
            Self::Rgba {
                width,
                height,
                rgba,
            } => {
                obj.insert("format".into(), JsonValue::String("rgba".into()));
                obj.insert("width".into(), JsonValue::Integer(i64::from(*width)));
                obj.insert("height".into(), JsonValue::Integer(i64::from(*height)));
                obj.insert("rgba_base64".into(), JsonValue::String(encode_base64(rgba)));
            }
            Self::Png { bytes } => {
                obj.insert("format".into(), JsonValue::String("png".into()));
                obj.insert("png_base64".into(), JsonValue::String(encode_base64(bytes)));
            }
        }
        JsonValue::Object(obj)
    }
}

/// Validated stored frame payload for a persisted custom Buddy sprite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomBuddyFrameData {
    /// Tightly packed RGBA8 pixel buffer persisted as `<state>_<idx>.rgba`.
    Rgba {
        /// Validated pixel width (`1..=128`).
        width: u32,
        /// Validated pixel height (`1..=128`).
        height: u32,
        /// Tightly packed RGBA8 bytes (`width * height * 4`).
        rgba: Vec<u8>,
    },
    /// Validated PNG image file persisted as `<state>_<idx>.png`.
    Png {
        /// Validated PNG `IHDR` width (`1..=128`).
        width: u32,
        /// Validated PNG `IHDR` height (`1..=128`).
        height: u32,
        /// Raw PNG bytes.
        bytes: Vec<u8>,
    },
}

impl CustomBuddyFrameData {
    /// Returns the validated `(width, height)` pixel dimensions of this frame.
    pub const fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgba { width, height, .. } | Self::Png { width, height, .. } => (*width, *height),
        }
    }

    /// Returns the storage format string written to `manifest.json` (`"rgba"` or `"png"`).
    pub const fn format_str(&self) -> &'static str {
        match self {
            Self::Rgba { .. } => "rgba",
            Self::Png { .. } => "png",
        }
    }

    /// Returns the file extension matching this frame's persisted payload (`"rgba"` or `"png"`).
    pub const fn extension(&self) -> &'static str {
        self.format_str()
    }

    /// Returns the raw file bytes persisted on disk for this frame.
    pub fn file_bytes(&self) -> &[u8] {
        match self {
            Self::Rgba { rgba, .. } => rgba,
            Self::Png { bytes, .. } => bytes,
        }
    }

    /// Resolves this frame into a render-ready `CustomSpriteGrid`, invoking `decode_png` for PNG frames.
    pub fn to_sprite_grid<F>(&self, decode_png: &F) -> Result<CustomSpriteGrid, AssetError>
    where
        F: Fn(&[u8]) -> Result<(u32, u32, Vec<u8>), String>,
    {
        match self {
            Self::Rgba {
                width,
                height,
                rgba,
            } => CustomSpriteGrid::new(*width, *height, rgba.clone()).map_err(|err| {
                AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: err.to_string(),
                }
            }),
            Self::Png { bytes, .. } => {
                let (width, height, rgba) =
                    decode_png(bytes).map_err(|message| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: format!("failed to decode buddy PNG frame: {message}"),
                    })?;
                CustomSpriteGrid::new(width, height, rgba).map_err(|err| AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: err.to_string(),
                })
            }
        }
    }
}

/// Persisted multi-state custom Buddy character loaded from `assets/buddies/<id>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomBuddyAsset {
    /// Validated lowercase slug matching `^[a-z0-9][a-z0-9_-]{0,47}$`.
    pub id: String,
    /// Human-readable character label shown in the Choose Character picker.
    pub label: String,
    /// Optional concise description stored in `manifest.json`.
    pub description: Option<String>,
    /// Validated frame sequences keyed by animation state (`idle`, `working`, `attention`, `error`).
    pub states: BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameData>>,
}

impl CustomBuddyAsset {
    /// Derives a clean title-cased default display label from a validated Buddy slug.
    pub fn default_label_from_id(id: &str) -> String {
        default_label_from_slug(id)
    }

    /// Returns the stored frame slice for `state`, or an empty slice if `state` was omitted.
    pub fn frames_for(&self, state: CustomBuddyState) -> &[CustomBuddyFrameData] {
        self.states.get(&state).map_or(&[], Vec::as_slice)
    }

    /// Resolves all four pose frame sequences into an animated `CustomBuddyCharacter` ready for `BuddyStateController`.
    ///
    /// Omitted poses cleanly inherit from `idle` or `working` (or the first available state) so
    /// every Session status always renders a valid frame.
    pub fn to_character<F>(&self, decode_png: F) -> Result<Arc<CustomBuddyCharacter>, AssetError>
    where
        F: Fn(&[u8]) -> Result<(u32, u32, Vec<u8>), String>,
    {
        let mut resolved: BTreeMap<CustomBuddyState, Vec<CustomSpriteGrid>> = BTreeMap::new();
        for (&state, frames) in &self.states {
            if frames.is_empty() {
                continue;
            }
            let mut grids = Vec::with_capacity(frames.len());
            for frame in frames {
                grids.push(frame.to_sprite_grid(&decode_png)?);
            }
            resolved.insert(state, grids);
        }

        let fallback = resolved
            .get(&CustomBuddyState::Idle)
            .or_else(|| resolved.get(&CustomBuddyState::Working))
            .or_else(|| resolved.values().next())
            .cloned()
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "custom buddy must contain at least one frame".into(),
            })?;

        let idle = resolved
            .get(&CustomBuddyState::Idle)
            .cloned()
            .unwrap_or_else(|| fallback.clone());
        let working = resolved
            .get(&CustomBuddyState::Working)
            .cloned()
            .unwrap_or_else(|| idle.clone());
        let attention = resolved
            .get(&CustomBuddyState::Attention)
            .cloned()
            .unwrap_or_else(|| working.clone());
        let error = resolved
            .get(&CustomBuddyState::Error)
            .cloned()
            .unwrap_or_else(|| attention.clone());

        Ok(Arc::new(CustomBuddyCharacter::new(
            self.id.clone(),
            self.label.clone(),
            idle,
            working,
            attention,
            error,
        )))
    }

    /// Serializes metadata summary (id, label, description, and per-state frame counts) for MCP/CLI responses.
    pub fn summary_to_json(&self) -> JsonValue {
        let mut root = BTreeMap::new();
        root.insert("id".into(), JsonValue::String(self.id.clone()));
        root.insert("label".into(), JsonValue::String(self.label.clone()));
        root.insert(
            "description".into(),
            match &self.description {
                Some(desc) => JsonValue::String(desc.clone()),
                None => JsonValue::Null,
            },
        );
        let mut counts = BTreeMap::new();
        for state in CustomBuddyState::ALL {
            counts.insert(
                state.as_str().into(),
                JsonValue::Integer(self.frames_for(state).len() as i64),
            );
        }
        root.insert("frame_counts".into(), JsonValue::Object(counts));
        JsonValue::Object(root)
    }

    /// Parses a `frames` map from a `create_buddy_sprite` JSON payload into validated `CustomBuddyFrameInput` lists.
    pub fn parse_frame_inputs_json(
        value: &JsonValue,
    ) -> Result<BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameInput>>, AssetError> {
        let Some(obj) = value.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "`frames` must be a JSON object mapping state names (idle/working/attention/error) to frame(s)".into(),
            });
        };
        if obj.is_empty() {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message:
                    "`frames` must define at least one state (for example `idle` or `working`)"
                        .into(),
            });
        }
        let mut out = BTreeMap::new();
        for (raw_state, raw_frames) in obj {
            let state = CustomBuddyState::parse(raw_state)?;
            let parsed_frames = match raw_frames {
                JsonValue::Array(items) => {
                    if items.is_empty() || items.len() > MAX_BUDDY_FRAMES_PER_STATE {
                        return Err(AssetError::Validation {
                            category: AssetCategory::Buddy,
                            message: format!(
                                "state `{}` must contain 1..={MAX_BUDDY_FRAMES_PER_STATE} frames",
                                state.as_str()
                            ),
                        });
                    }
                    let mut list = Vec::with_capacity(items.len());
                    for item in items {
                        list.push(CustomBuddyFrameInput::from_json(item)?);
                    }
                    list
                }
                JsonValue::Object(_) => vec![CustomBuddyFrameInput::from_json(raw_frames)?],
                _ => {
                    return Err(AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: format!(
                            "state `{}` must be a frame object or array of frame objects",
                            state.as_str()
                        ),
                    });
                }
            };
            out.insert(state, parsed_frames);
        }
        Ok(out)
    }

    /// Loads a custom Buddy directory (`manifest.json` + frame files) from `buddy_dir`.
    pub fn load_from_dir(buddy_dir: &Path, expected_id: &str) -> Result<Self, AssetError> {
        reject_if_symlink(buddy_dir)?;
        let id = validate_asset_id(expected_id)?;
        let manifest_path = buddy_dir.join(BUDDY_MANIFEST_FILENAME);
        let raw_manifest = read_bounded_utf8_file(
            &manifest_path,
            AssetCategory::Buddy,
            MAX_BUDDY_MANIFEST_JSON_BYTES,
        )?;
        let parsed = parse_json(&raw_manifest).map_err(|err| AssetError::Validation {
            category: AssetCategory::Buddy,
            message: err.to_string(),
        })?;
        let Some(root) = parsed.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "buddy manifest must be a JSON object".into(),
            });
        };
        let version = root
            .get("version")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "missing or invalid integer `version`".into(),
            })?;
        if version != u64::from(ASSET_SCHEMA_VERSION) {
            return Err(AssetError::UnsupportedVersion {
                category: AssetCategory::Buddy,
                version,
            });
        }
        let manifest_id =
            root.get("id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: "missing required string `id` in manifest".into(),
                })?;
        if manifest_id != id {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: format!("manifest id `{manifest_id}` does not match directory `{id}`"),
            });
        }
        let label = resolve_asset_label(
            AssetCategory::Buddy,
            &id,
            root.get("label").and_then(JsonValue::as_str),
        )?;
        let description = parse_optional_description(root.get("description"))?;

        let raw_states = root
            .get("states")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "missing required object `states` in manifest".into(),
            })?;
        let mut states = BTreeMap::new();
        for (state_key, raw_list) in raw_states {
            let state = CustomBuddyState::parse(state_key)?;
            let Some(entries) = raw_list.as_array() else {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: format!("manifest state `{state_key}` must be an array"),
                });
            };
            if entries.is_empty() || entries.len() > MAX_BUDDY_FRAMES_PER_STATE {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: format!(
                        "manifest state `{state_key}` must have 1..={MAX_BUDDY_FRAMES_PER_STATE} frames"
                    ),
                });
            }
            let mut frames = Vec::with_capacity(entries.len());
            for entry in entries {
                let Some(entry_obj) = entry.as_object() else {
                    return Err(AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "manifest frame entry must be an object".into(),
                    });
                };
                let file_name = entry_obj
                    .get("file")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "manifest frame entry missing `file`".into(),
                    })?;
                validate_safe_frame_filename(file_name)?;
                let format = entry_obj
                    .get("format")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::Buddy,
                        message: "manifest frame entry missing `format`".into(),
                    })?;
                let frame_path = buddy_dir.join(file_name);
                let bytes = read_bounded_bytes_file(
                    &frame_path,
                    AssetCategory::Buddy,
                    MAX_BUDDY_FRAME_FILE_BYTES,
                )?;
                let frame = match format {
                    "rgba" => {
                        let width = entry_obj
                            .get("width")
                            .and_then(JsonValue::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(|| AssetError::Validation {
                                category: AssetCategory::Buddy,
                                message: "manifest rgba frame missing `width`".into(),
                            })?;
                        let height = entry_obj
                            .get("height")
                            .and_then(JsonValue::as_u64)
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(|| AssetError::Validation {
                                category: AssetCategory::Buddy,
                                message: "manifest rgba frame missing `height`".into(),
                            })?;
                        validate_rgba_frame(width, height, &bytes)?;
                        CustomBuddyFrameData::Rgba {
                            width,
                            height,
                            rgba: bytes,
                        }
                    }
                    "png" => {
                        let (width, height) = validate_png_header(&bytes)?;
                        CustomBuddyFrameData::Png {
                            width,
                            height,
                            bytes,
                        }
                    }
                    other => {
                        return Err(AssetError::Validation {
                            category: AssetCategory::Buddy,
                            message: format!("unsupported manifest frame format `{other}`"),
                        });
                    }
                };
                frames.push(frame);
            }
            states.insert(state, frames);
        }

        if states.is_empty() {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "buddy manifest must contain at least one state".into(),
            });
        }

        Ok(Self {
            id,
            label,
            description,
            states,
        })
    }
}

/// Validates an optional Buddy description field against length and control-character rules.
fn parse_optional_description(raw: Option<&JsonValue>) -> Result<Option<String>, AssetError> {
    match raw {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let count = trimmed.chars().count();
            if count > MAX_ASSET_DESCRIPTION_CHARS {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: format!(
                        "description length {count} exceeds maximum {MAX_ASSET_DESCRIPTION_CHARS} characters"
                    ),
                });
            }
            if trimmed.chars().any(char::is_control) {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: "description must not contain control characters".into(),
                });
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: "`description` must be a string or null".into(),
        }),
    }
}

/// Validates that a frame filename referenced by `manifest.json` is a single safe basename with no path separators.
fn validate_safe_frame_filename(name: &str) -> Result<(), AssetError> {
    if name.is_empty()
        || name.len() > 64
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.starts_with('.')
        || !name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.'))
    {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: format!("unsafe buddy frame filename `{name}`"),
        });
    }
    Ok(())
}

/// Parses a `#RRGGBB` or `#RRGGBBAA` hex color string into `[r, g, b, a]` bytes.
fn parse_hex_rgba_color(raw: &str) -> Option<[u8; 4]> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            Some([
                ((rgb >> 16) & 0xFF) as u8,
                ((rgb >> 8) & 0xFF) as u8,
                (rgb & 0xFF) as u8,
                255,
            ])
        }
        8 => {
            let rgba = u32::from_str_radix(hex, 16).ok()?;
            Some([
                ((rgba >> 24) & 0xFF) as u8,
                ((rgba >> 16) & 0xFF) as u8,
                ((rgba >> 8) & 0xFF) as u8,
                (rgba & 0xFF) as u8,
            ])
        }
        _ => None,
    }
}

/// Decodes a compact character `pixel_grid` and color `palette` into validated tightly packed RGBA8 bytes.
fn decode_pixel_grid(
    palette: &BTreeMap<String, String>,
    rows: &[String],
) -> Result<(u32, u32, Vec<u8>), AssetError> {
    if rows.is_empty() || rows.len() > MAX_PIXEL_GRID_DIM as usize {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: format!("pixel_grid `rows` height must be 1..={MAX_PIXEL_GRID_DIM}"),
        });
    }
    let mut color_lookup: BTreeMap<char, [u8; 4]> = BTreeMap::new();
    for (symbol, hex) in palette {
        let mut chars = symbol.chars();
        let Some(ch) = chars.next() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "pixel_grid palette key cannot be empty".into(),
            });
        };
        if chars.next().is_some() {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: format!("pixel_grid palette key `{symbol}` must be a single character"),
            });
        }
        let rgba = parse_hex_rgba_color(hex).ok_or_else(|| AssetError::Validation {
            category: AssetCategory::Buddy,
            message: format!(
                "invalid pixel_grid color `{hex}` for `{symbol}` (expected #RRGGBB or #RRGGBBAA)"
            ),
        })?;
        color_lookup.insert(ch, rgba);
    }

    let width = rows[0].chars().count();
    if width == 0 || width > MAX_PIXEL_GRID_DIM as usize {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: format!("pixel_grid row width must be 1..={MAX_PIXEL_GRID_DIM}"),
        });
    }
    let height = rows.len();
    let total_bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(RGBA_BYTES_PER_PIXEL))
        .ok_or_else(|| AssetError::Validation {
            category: AssetCategory::Buddy,
            message: "pixel_grid byte size overflow".into(),
        })?;
    let mut out = Vec::with_capacity(total_bytes);
    for (row_idx, row) in rows.iter().enumerate() {
        let row_width = row.chars().count();
        if row_width != width {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: format!(
                    "pixel_grid row {row_idx} width {row_width} does not match expected width {width}"
                ),
            });
        }
        for ch in row.chars() {
            let rgba = if let Some(&color) = color_lookup.get(&ch) {
                color
            } else if ch == '.' || ch == ' ' {
                [0, 0, 0, 0]
            } else {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: format!("pixel_grid symbol `{ch}` is missing from `palette`"),
                });
            };
            out.extend_from_slice(&rgba);
        }
    }
    Ok((width as u32, height as u32, out))
}

/// Validates RGBA frame dimensions (`1..=MAX_CUSTOM_SPRITE_DIM`) and exact byte length (`PROG-064`).
fn validate_rgba_frame(width: u32, height: u32, rgba: &[u8]) -> Result<(), AssetError> {
    if width == 0 || height == 0 || width > MAX_CUSTOM_SPRITE_DIM || height > MAX_CUSTOM_SPRITE_DIM
    {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: format!(
                "invalid buddy sprite dimensions {width}x{height} (must be 1..={MAX_CUSTOM_SPRITE_DIM})"
            ),
        });
    }
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|p| p.checked_mul(RGBA_BYTES_PER_PIXEL))
        .ok_or_else(|| AssetError::Validation {
            category: AssetCategory::Buddy,
            message: "buddy sprite byte size overflow".into(),
        })?;
    if rgba.len() != expected {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: format!(
                "buddy RGBA buffer length {} does not match expected {expected}",
                rgba.len()
            ),
        });
    }
    Ok(())
}

/// Validates PNG magic bytes, size ceiling, and `IHDR` dimensions (`1..=MAX_CUSTOM_SPRITE_DIM`) without external crates (`PROG-026`).
fn validate_png_header(bytes: &[u8]) -> Result<(u32, u32), AssetError> {
    if bytes.len() > MAX_BUDDY_FRAME_FILE_BYTES {
        return Err(AssetError::PayloadTooLarge {
            category: AssetCategory::Buddy,
            max_bytes: MAX_BUDDY_FRAME_FILE_BYTES,
            actual_bytes: bytes.len(),
        });
    }
    if bytes.len() < MIN_PNG_IHDR_BYTES || bytes[..8] != PNG_MAGIC_HEADER {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: "invalid PNG frame header".into(),
        });
    }
    let chunk_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if chunk_len != 13 || &bytes[12..16] != b"IHDR" {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: "PNG frame missing valid IHDR chunk".into(),
        });
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > MAX_CUSTOM_SPRITE_DIM || height > MAX_CUSTOM_SPRITE_DIM
    {
        return Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            message: format!(
                "PNG frame dimensions {width}x{height} out of bounds (must be 1..={MAX_CUSTOM_SPRITE_DIM})"
            ),
        });
    }
    Ok((width, height))
}

/// Builds the canonical composite character ID `"pack:<pack-id>:<char-id>"` for a local Buddy pack character (`RULE-027`).
pub fn local_pack_character_id(pack_id: &str, char_id: &str) -> String {
    format!("{LOCAL_PACK_BUDDY_PREFIX}{pack_id}:{char_id}")
}

/// Parses and validates a composite `"pack:<pack-id>:<char-id>"` identifier into `Some((pack_id, char_id))`.
pub fn parse_local_pack_character_id(raw: &str) -> Option<(&str, &str)> {
    let rest = raw.strip_prefix(LOCAL_PACK_BUDDY_PREFIX)?;
    let (pack_id, char_id) = rest.split_once(':')?;
    if char_id.contains(':') {
        return None;
    }
    validate_asset_id(pack_id).ok()?;
    validate_asset_id(char_id).ok()?;
    Some((pack_id, char_id))
}

/// Validates either a standalone custom Buddy slug or a composite `"pack:<pack-id>:<char-id>"` selection ID (`RULE-027`).
pub fn validate_buddy_selection_id(raw: &str) -> Result<String, AssetError> {
    if raw.starts_with(LOCAL_PACK_BUDDY_PREFIX) {
        if parse_local_pack_character_id(raw).is_some() {
            Ok(raw.to_string())
        } else {
            Err(AssetError::InvalidId {
                id: raw.to_string(),
                reason: "pack character id must match `pack:<pack-id>:<char-id>` with valid slugs"
                    .into(),
            })
        }
    } else {
        validate_asset_id(raw)
    }
}

/// Clears pixels matching `key_rgb` within per-channel `tolerance` to transparent `[0, 0, 0, 0]`.
pub fn apply_chroma_key_rgba(rgba: &mut [u8], key_rgb: [u8; 3], tolerance: u8) {
    for pixel in rgba.as_chunks_mut::<RGBA_BYTES_PER_PIXEL>().0 {
        let dr = pixel[0].abs_diff(key_rgb[0]);
        let dg = pixel[1].abs_diff(key_rgb[1]);
        let db = pixel[2].abs_diff(key_rgb[2]);
        if dr <= tolerance && dg <= tolerance && db <= tolerance {
            *pixel = [0, 0, 0, 0];
        }
    }
}

/// Slices a decoded 1-to-4-row RGBA sprite strip into `(idle, working, attention, error)` pose frame sequences (`PROG-064`).
///
/// Row mapping matches `BuddyPose::index()` and built-in strips:
/// row 0 = `working` (`Typing`), row 1 = `attention` (`Waving`), row 2 = `idle` (`Snoozing`), row 3 = `error` (`Alarmed`).
/// Strips with fewer than 4 rows inherit missing poses cleanly from earlier rows.
#[allow(clippy::type_complexity)]
pub fn slice_strip_pose_frames(
    rgba: &[u8],
    sheet_width: u32,
    sheet_height: u32,
    frame_width: u32,
    frame_height: u32,
    frames_per_pose: usize,
) -> Result<
    (
        Vec<CustomSpriteGrid>,
        Vec<CustomSpriteGrid>,
        Vec<CustomSpriteGrid>,
        Vec<CustomSpriteGrid>,
    ),
    AssetError,
> {
    if frame_width == 0
        || frame_height == 0
        || frame_width > MAX_CUSTOM_SPRITE_DIM
        || frame_height > MAX_CUSTOM_SPRITE_DIM
    {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "invalid pack frame dimensions {frame_width}x{frame_height} (must be 1..={MAX_CUSTOM_SPRITE_DIM})"
            ),
        });
    }
    if frames_per_pose == 0 || frames_per_pose > MAX_PACK_FRAMES_PER_POSE {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "frames_per_pose {frames_per_pose} out of bounds (must be 1..={MAX_PACK_FRAMES_PER_POSE})"
            ),
        });
    }
    if sheet_width == 0
        || sheet_height == 0
        || sheet_width > MAX_PACK_STRIP_DIM
        || sheet_height > MAX_PACK_STRIP_DIM
    {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "pack strip dimensions {sheet_width}x{sheet_height} out of bounds (must be 1..={MAX_PACK_STRIP_DIM})"
            ),
        });
    }
    let expected_sheet_bytes = usize::try_from(sheet_width)
        .ok()
        .and_then(|w| {
            usize::try_from(sheet_height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|pixels| pixels.checked_mul(RGBA_BYTES_PER_PIXEL))
        .ok_or_else(|| AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: "pack strip byte size overflow".into(),
        })?;
    if rgba.len() != expected_sheet_bytes {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "pack strip RGBA buffer length {} does not match expected {expected_sheet_bytes}",
                rgba.len()
            ),
        });
    }
    let required_width = u32::try_from(frames_per_pose)
        .ok()
        .and_then(|count| frame_width.checked_mul(count))
        .ok_or_else(|| AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: "pack strip width arithmetic overflow".into(),
        })?;
    if sheet_width < required_width || sheet_height < frame_height {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "pack strip {sheet_width}x{sheet_height} is smaller than required {required_width}x{frame_height}"
            ),
        });
    }

    let slice_row = |row_index: u32| -> Result<Vec<CustomSpriteGrid>, AssetError> {
        let src_y_base =
            row_index
                .checked_mul(frame_height)
                .ok_or_else(|| AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: "pack strip row offset overflow".into(),
                })? as usize;
        let fw = frame_width as usize;
        let fh = frame_height as usize;
        let sw = sheet_width as usize;
        let row_bytes = fw * RGBA_BYTES_PER_PIXEL;
        let mut frames = Vec::with_capacity(frames_per_pose);
        for frame_idx in 0..frames_per_pose {
            let src_x = frame_idx * fw;
            let mut frame_rgba = Vec::with_capacity(row_bytes * fh);
            for py in 0..fh {
                let start = ((src_y_base + py) * sw + src_x) * RGBA_BYTES_PER_PIXEL;
                let end = start + row_bytes;
                let slice = rgba.get(start..end).ok_or_else(|| AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: "pack strip slice out of bounds".into(),
                })?;
                frame_rgba.extend_from_slice(slice);
            }
            let grid =
                CustomSpriteGrid::new(frame_width, frame_height, frame_rgba).map_err(|err| {
                    AssetError::Validation {
                        category: AssetCategory::BuddyPack,
                        message: err.to_string(),
                    }
                })?;
            frames.push(grid);
        }
        Ok(frames)
    };

    let available_rows = sheet_height / frame_height;
    let working = slice_row(0)?;
    let attention = if available_rows >= 2 {
        slice_row(1)?
    } else {
        working.clone()
    };
    let idle = if available_rows >= 3 {
        slice_row(2)?
    } else {
        working.clone()
    };
    let error = if available_rows >= 4 {
        slice_row(3)?
    } else {
        attention.clone()
    };
    Ok((idle, working, attention, error))
}

/// Persisted character entry inside a local Buddy sprite pack (`assets/packs/<pack-id>/pack.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBuddyPackCharacterAsset {
    /// Validated lowercase character slug unique within its owning pack.
    pub id: String,
    /// Human-readable character display label shown in picker grids.
    pub label: String,
    /// Validated relative path inside the pack directory referencing the strip PNG.
    pub strip_png_rel_path: String,
    /// Frame cell width in pixels (`1..=MAX_CUSTOM_SPRITE_DIM`).
    pub frame_width: u32,
    /// Frame cell height in pixels (`1..=MAX_CUSTOM_SPRITE_DIM`).
    pub frame_height: u32,
    /// Number of horizontal animation frames per pose row (`1..=MAX_PACK_FRAMES_PER_POSE`).
    pub frames_per_pose: usize,
    /// Optional RGB chroma-key transparency color (`[r, g, b]`).
    pub chroma_key_rgb: Option<[u8; 3]>,
    /// Per-channel chroma-key match tolerance (`0` = exact match).
    pub chroma_key_tolerance: u8,
    /// Validated raw PNG bytes loaded from `strip_png_rel_path`.
    pub strip_png_bytes: Vec<u8>,
}

/// Persisted local Buddy sprite pack loaded from `assets/packs/<id>/pack.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBuddyPackAsset {
    /// Validated lowercase pack slug matching the containing directory name.
    pub id: String,
    /// Human-readable pack tab and Settings card heading label.
    pub label: String,
    /// Optional short description shown in Settings.
    pub description: Option<String>,
    /// When `true`, stays hidden from UI pickers and Settings until unlocked via the 8-fast-click Easter egg.
    pub hidden: bool,
    /// Ordered validated character strip assets in this pack (`1..=MAX_CHARACTERS_PER_PACK`).
    pub characters: Vec<LocalBuddyPackCharacterAsset>,
}

impl LocalBuddyPackAsset {
    /// Loads and strictly validates `assets/packs/<expected_id>/pack.json` and all referenced strip PNGs (`RULE-025`).
    pub fn load_from_dir(pack_dir: &Path, expected_id: &str) -> Result<Self, AssetError> {
        reject_if_symlink(pack_dir)?;
        let id = validate_asset_id(expected_id)?;
        let manifest_path = pack_dir.join(PACK_MANIFEST_FILENAME);
        let raw_manifest = read_bounded_utf8_file(
            &manifest_path,
            AssetCategory::BuddyPack,
            MAX_PACK_MANIFEST_JSON_BYTES,
        )?;
        let parsed = parse_json(&raw_manifest).map_err(|err| AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: err.to_string(),
        })?;
        let Some(root) = parsed.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::BuddyPack,
                message: "pack.json root must be a JSON object".into(),
            });
        };
        let version = root
            .get("version")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::BuddyPack,
                message: "pack.json missing integer `version`".into(),
            })?;
        if version != u64::from(ASSET_SCHEMA_VERSION) {
            return Err(AssetError::UnsupportedVersion {
                category: AssetCategory::BuddyPack,
                version,
            });
        }
        let manifest_id =
            root.get("id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: "pack.json missing required string `id`".into(),
                })?;
        if manifest_id != id {
            return Err(AssetError::Validation {
                category: AssetCategory::BuddyPack,
                message: format!("pack.json id `{manifest_id}` does not match directory `{id}`"),
            });
        }
        let label = resolve_asset_label(
            AssetCategory::BuddyPack,
            &id,
            root.get("label").and_then(JsonValue::as_str),
        )?;
        let description = parse_optional_description(root.get("description"))?;
        let hidden = match root.get("hidden") {
            None | Some(JsonValue::Null) => false,
            Some(JsonValue::Bool(flag)) => *flag,
            Some(_) => {
                return Err(AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: "pack.json `hidden` must be a boolean or null".into(),
                });
            }
        };
        let default_chroma_key_rgb = parse_optional_rgb_array(root.get("chroma_key_rgb"))?;
        let default_chroma_key_tolerance =
            parse_optional_u8(root.get("chroma_key_tolerance"), "chroma_key_tolerance")?
                .unwrap_or(0);

        let raw_characters = root
            .get("characters")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::BuddyPack,
                message: "pack.json missing required array `characters`".into(),
            })?;
        if raw_characters.is_empty() || raw_characters.len() > MAX_CHARACTERS_PER_PACK {
            return Err(AssetError::Validation {
                category: AssetCategory::BuddyPack,
                message: format!(
                    "pack.json `characters` must contain 1..={MAX_CHARACTERS_PER_PACK} entries"
                ),
            });
        }

        let mut characters = Vec::with_capacity(raw_characters.len());
        let mut seen_ids = std::collections::BTreeSet::new();
        for entry in raw_characters {
            let Some(obj) = entry.as_object() else {
                return Err(AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: "each pack character entry must be a JSON object".into(),
                });
            };
            let raw_char_id = obj.get("id").and_then(JsonValue::as_str).ok_or_else(|| {
                AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: "pack character missing required string `id`".into(),
                }
            })?;
            let char_id = validate_asset_id(raw_char_id)?;
            if !seen_ids.insert(char_id.clone()) {
                return Err(AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: format!("duplicate character id `{char_id}` in pack `{id}`"),
                });
            }
            let char_label = resolve_asset_label(
                AssetCategory::BuddyPack,
                &char_id,
                obj.get("label").and_then(JsonValue::as_str),
            )?;
            let strip_png_rel_path = obj
                .get("strip_png")
                .or_else(|| obj.get("sheet"))
                .and_then(JsonValue::as_str)
                .ok_or_else(|| AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: format!("pack character `{char_id}` missing required `strip_png`"),
                })?;
            let rel_segments = validate_safe_pack_relative_png_path(strip_png_rel_path)?;
            let frame_width = parse_pack_frame_dim(obj.get("frame_width"), "frame_width")?;
            let frame_height = parse_pack_frame_dim(obj.get("frame_height"), "frame_height")?;
            let frames_per_pose = match obj.get("frames_per_pose") {
                None | Some(JsonValue::Null) => 1usize,
                Some(JsonValue::Integer(n)) if *n >= 1 && *n <= MAX_PACK_FRAMES_PER_POSE as i64 => {
                    *n as usize
                }
                Some(_) => {
                    return Err(AssetError::Validation {
                        category: AssetCategory::BuddyPack,
                        message: format!(
                            "pack character `{char_id}` `frames_per_pose` must be 1..={MAX_PACK_FRAMES_PER_POSE}"
                        ),
                    });
                }
            };
            let chroma_key_rgb = match obj.get("chroma_key_rgb") {
                None | Some(JsonValue::Null) => default_chroma_key_rgb,
                Some(val) => parse_optional_rgb_array(Some(val))?,
            };
            let chroma_key_tolerance =
                parse_optional_u8(obj.get("chroma_key_tolerance"), "chroma_key_tolerance")?
                    .unwrap_or(default_chroma_key_tolerance);

            let mut resolved_path = pack_dir.to_path_buf();
            for segment in &rel_segments {
                resolved_path.push(segment);
                reject_if_symlink(&resolved_path)?;
            }
            let strip_png_bytes = read_bounded_bytes_file(
                &resolved_path,
                AssetCategory::BuddyPack,
                MAX_PACK_STRIP_PNG_BYTES,
            )?;
            validate_pack_strip_png_header(
                &strip_png_bytes,
                frame_width,
                frame_height,
                frames_per_pose,
            )?;

            characters.push(LocalBuddyPackCharacterAsset {
                id: char_id,
                label: char_label,
                strip_png_rel_path: strip_png_rel_path.to_string(),
                frame_width,
                frame_height,
                frames_per_pose,
                chroma_key_rgb,
                chroma_key_tolerance,
                strip_png_bytes,
            });
        }

        Ok(Self {
            id,
            label,
            description,
            hidden,
            characters,
        })
    }

    /// Decodes all character strip PNGs, applies optional chroma-keying, and slices pose frames into a render-ready `LocalBuddyPack`.
    pub fn to_pack<F>(&self, decode_png: F) -> Result<Arc<LocalBuddyPack>, AssetError>
    where
        F: Fn(&[u8]) -> Result<(u32, u32, Vec<u8>), String>,
    {
        let mut decoded_chars = Vec::with_capacity(self.characters.len());
        for ch in &self.characters {
            let (sheet_w, sheet_h, mut rgba) =
                decode_png(&ch.strip_png_bytes).map_err(|message| AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: format!(
                        "failed to decode pack `{}` character `{}` PNG: {message}",
                        self.id, ch.id
                    ),
                })?;
            if let Some(key_rgb) = ch.chroma_key_rgb {
                apply_chroma_key_rgba(&mut rgba, key_rgb, ch.chroma_key_tolerance);
            }
            let (idle, working, attention, error) = slice_strip_pose_frames(
                &rgba,
                sheet_w,
                sheet_h,
                ch.frame_width,
                ch.frame_height,
                ch.frames_per_pose,
            )?;
            decoded_chars.push(Arc::new(CustomBuddyCharacter::new(
                local_pack_character_id(&self.id, &ch.id),
                ch.label.clone(),
                idle,
                working,
                attention,
                error,
            )));
        }
        Ok(Arc::new(LocalBuddyPack::new(
            self.id.clone(),
            self.label.clone(),
            self.description.clone(),
            self.hidden,
            decoded_chars,
        )))
    }
}

/// Validates a safe relative PNG path inside a local Buddy pack directory, rejecting absolute paths, backslashes, `..`, and hidden segments.
fn validate_safe_pack_relative_png_path(raw: &str) -> Result<Vec<String>, AssetError> {
    if raw.is_empty()
        || raw.len() > MAX_PACK_RELATIVE_PATH_BYTES
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
    {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!("unsafe pack strip_png path `{raw}`"),
        });
    }
    let segments: Vec<&str> = raw.split('/').collect();
    if segments.is_empty() || segments.len() > MAX_PACK_RELATIVE_PATH_SEGMENTS {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!("unsafe pack strip_png path `{raw}`"),
        });
    }
    let mut validated = Vec::with_capacity(segments.len());
    for seg in &segments {
        if seg.is_empty()
            || *seg == "."
            || *seg == ".."
            || seg.starts_with('.')
            || !seg.bytes().all(|b| {
                matches!(
                    b,
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.'
                )
            })
        {
            return Err(AssetError::Validation {
                category: AssetCategory::BuddyPack,
                message: format!("unsafe pack strip_png path `{raw}`"),
            });
        }
        validated.push((*seg).to_string());
    }
    let last = validated.last().map(String::as_str).unwrap_or("");
    if !last.to_ascii_lowercase().ends_with(".png") {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!("pack strip_png `{raw}` must have a .png extension"),
        });
    }
    Ok(validated)
}

/// Parses a required pack frame dimension integer in `1..=MAX_CUSTOM_SPRITE_DIM`.
fn parse_pack_frame_dim(value: Option<&JsonValue>, field: &str) -> Result<u32, AssetError> {
    let raw = value
        .and_then(JsonValue::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!("pack character missing positive integer `{field}`"),
        })?;
    if raw == 0 || raw > MAX_CUSTOM_SPRITE_DIM {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "pack character `{field}` {raw} out of bounds (must be 1..={MAX_CUSTOM_SPRITE_DIM})"
            ),
        });
    }
    Ok(raw)
}

/// Parses an optional `[r, g, b]` JSON integer array (`0..=255`) for pack chroma-key transparency.
fn parse_optional_rgb_array(value: Option<&JsonValue>) -> Result<Option<[u8; 3]>, AssetError> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Array(items)) if items.len() == 3 => {
            let mut rgb = [0u8; 3];
            for (idx, item) in items.iter().enumerate() {
                let channel = item
                    .as_u64()
                    .and_then(|v| u8::try_from(v).ok())
                    .ok_or_else(|| AssetError::Validation {
                        category: AssetCategory::BuddyPack,
                        message: "`chroma_key_rgb` entries must be integers in 0..=255".into(),
                    })?;
                rgb[idx] = channel;
            }
            Ok(Some(rgb))
        }
        Some(_) => Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: "`chroma_key_rgb` must be a 3-element [r, g, b] array or null".into(),
        }),
    }
}

/// Parses an optional `u8` integer field (`0..=255`) inside a local Buddy pack manifest.
fn parse_optional_u8(value: Option<&JsonValue>, field: &str) -> Result<Option<u8>, AssetError> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Integer(v)) if (0..=255).contains(v) => Ok(Some(*v as u8)),
        Some(_) => Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!("`{field}` must be an integer in 0..=255 or null"),
        }),
    }
}

/// Validates PNG magic bytes, size ceiling, and `IHDR` dimensions for a local Buddy pack strip PNG (`PROG-064`).
fn validate_pack_strip_png_header(
    bytes: &[u8],
    frame_width: u32,
    frame_height: u32,
    frames_per_pose: usize,
) -> Result<(u32, u32), AssetError> {
    if bytes.len() > MAX_PACK_STRIP_PNG_BYTES {
        return Err(AssetError::PayloadTooLarge {
            category: AssetCategory::BuddyPack,
            max_bytes: MAX_PACK_STRIP_PNG_BYTES,
            actual_bytes: bytes.len(),
        });
    }
    if bytes.len() < MIN_PNG_IHDR_BYTES || bytes[..8] != PNG_MAGIC_HEADER {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: "invalid pack strip PNG header".into(),
        });
    }
    let chunk_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if chunk_len != 13 || &bytes[12..16] != b"IHDR" {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: "pack strip PNG missing valid IHDR chunk".into(),
        });
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > MAX_PACK_STRIP_DIM || height > MAX_PACK_STRIP_DIM {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "pack strip PNG dimensions {width}x{height} out of bounds (must be 1..={MAX_PACK_STRIP_DIM})"
            ),
        });
    }
    let min_width = u32::try_from(frames_per_pose)
        .ok()
        .and_then(|count| frame_width.checked_mul(count))
        .ok_or_else(|| AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: "pack strip width arithmetic overflow".into(),
        })?;
    if width < min_width || height < frame_height {
        return Err(AssetError::Validation {
            category: AssetCategory::BuddyPack,
            message: format!(
                "pack strip PNG {width}x{height} smaller than required {min_width}x{frame_height}"
            ),
        });
    }
    Ok((width, height))
}

/// Persisted active custom palette, workspace Buddy, and local pack selections stored at `assets/selections.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveAssetSelections {
    /// Active saved custom palette ID overriding `AppSettings::theme_preset`, or `None` when a built-in preset is active.
    pub palette_id: Option<String>,
    /// Active saved custom Buddy character ID applied workspace-wide to non-overridden Sessions, or `None`.
    pub workspace_buddy_id: Option<String>,
    /// Active local Buddy sprite pack ID applied workspace-wide to non-overridden Sessions, or `None`.
    pub workspace_pack_id: Option<String>,
}

impl ActiveAssetSelections {
    /// Serializes active selections into compact RFC 8259 JSON with a trailing newline.
    pub fn to_json_string(&self) -> String {
        let mut root = BTreeMap::new();
        root.insert(
            "version".into(),
            JsonValue::Integer(i64::from(ASSET_SCHEMA_VERSION)),
        );
        root.insert(
            "palette_id".into(),
            match &self.palette_id {
                Some(id) => JsonValue::String(id.clone()),
                None => JsonValue::Null,
            },
        );
        root.insert(
            "workspace_buddy_id".into(),
            match &self.workspace_buddy_id {
                Some(id) => JsonValue::String(id.clone()),
                None => JsonValue::Null,
            },
        );
        root.insert(
            "workspace_pack_id".into(),
            match &self.workspace_pack_id {
                Some(id) => JsonValue::String(id.clone()),
                None => JsonValue::Null,
            },
        );
        let mut text = JsonValue::Object(root).to_json_string();
        text.push('\n');
        text
    }

    /// Parses and validates `assets/selections.json`.
    pub fn parse_json(input: &str) -> Result<Self, AssetError> {
        if input.len() > MAX_SELECTIONS_JSON_BYTES {
            return Err(AssetError::PayloadTooLarge {
                category: AssetCategory::Palette,
                max_bytes: MAX_SELECTIONS_JSON_BYTES,
                actual_bytes: input.len(),
            });
        }
        let parsed = parse_json(input).map_err(|err| AssetError::Validation {
            category: AssetCategory::Palette,
            message: err.to_string(),
        })?;
        let Some(root) = parsed.as_object() else {
            return Err(AssetError::Validation {
                category: AssetCategory::Palette,
                message: "selections.json root must be an object".into(),
            });
        };
        let version = root
            .get("version")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| AssetError::Validation {
                category: AssetCategory::Palette,
                message: "selections.json missing integer `version`".into(),
            })?;
        if version != u64::from(ASSET_SCHEMA_VERSION) {
            return Err(AssetError::UnsupportedVersion {
                category: AssetCategory::Palette,
                version,
            });
        }
        let palette_id = match root.get("palette_id") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(raw)) => Some(validate_custom_palette_id(raw)?),
            Some(_) => {
                return Err(AssetError::Validation {
                    category: AssetCategory::Palette,
                    message: "selections.json `palette_id` must be a string or null".into(),
                });
            }
        };
        let workspace_buddy_id = match root.get("workspace_buddy_id") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(raw)) => Some(validate_buddy_selection_id(raw)?),
            Some(_) => {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: "selections.json `workspace_buddy_id` must be a string or null".into(),
                });
            }
        };
        let workspace_pack_id = match root.get("workspace_pack_id") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(raw)) => Some(validate_asset_id(raw)?),
            Some(_) => {
                return Err(AssetError::Validation {
                    category: AssetCategory::BuddyPack,
                    message: "selections.json `workspace_pack_id` must be a string or null".into(),
                });
            }
        };
        Ok(Self {
            palette_id,
            workspace_buddy_id,
            workspace_pack_id,
        })
    }
}

/// One asset file change a `stage_*` call leaves to the caller, so the UI thread can hand the fsync to a background writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetFileChange {
    /// Atomically write `payload` to `path` (`write_text_file_atomic`).
    Write { path: PathBuf, payload: String },
    /// Remove `path`; a missing file counts as done.
    Remove { path: PathBuf },
    /// Create `dir`, atomically write each `(file name, bytes)` into it in order, then remove its other files.
    WriteDir {
        dir: PathBuf,
        files: Vec<(String, Vec<u8>)>,
    },
    /// Remove `dir` and everything in it; a missing directory counts as done.
    RemoveDir { dir: PathBuf },
}

impl AssetFileChange {
    /// Returns the file or directory this change targets, so a writer can keep one pending change per target.
    pub fn path(&self) -> &Path {
        match self {
            Self::Write { path, .. } | Self::Remove { path } => path,
            Self::WriteDir { dir, .. } | Self::RemoveDir { dir } => dir,
        }
    }

    /// Applies this change synchronously on the calling thread.
    pub fn apply(&self) -> Result<(), AssetError> {
        match self {
            Self::Write { path, payload } => write_text_file_atomic(path, payload)
                .map_err(|(context, err)| AssetError::io(context, &err)),
            Self::Remove { path } => match fs::remove_file(path) {
                Err(err) if err.kind() != ErrorKind::NotFound => {
                    Err(AssetError::io(format!("remove {}", path.display()), &err))
                }
                _ => Ok(()),
            },
            Self::WriteDir { dir, files } => write_dir_files(dir, files),
            Self::RemoveDir { dir } => {
                reject_if_symlink(dir)?;
                match fs::remove_dir_all(dir) {
                    Err(err) if err.kind() != ErrorKind::NotFound => {
                        Err(AssetError::io(format!("remove {}", dir.display()), &err))
                    }
                    _ => Ok(()),
                }
            }
        }
    }
}

/// Creates `dir`, atomically writes `files` into it in order, then removes any other regular file left in it.
fn write_dir_files(dir: &Path, files: &[(String, Vec<u8>)]) -> Result<(), AssetError> {
    reject_if_symlink(dir)?;
    ensure_private_directory(dir).map_err(|(context, err)| AssetError::io(context, &err))?;
    for (name, bytes) in files {
        let path = dir.join(name);
        reject_if_symlink(&path)?;
        write_bytes_file_atomic(&path, bytes)
            .map_err(|(context, err)| AssetError::io(context, &err))?;
    }
    let entries =
        fs::read_dir(dir).map_err(|err| AssetError::io(format!("read {}", dir.display()), &err))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if files.iter().any(|(kept, _)| kept == name_str) {
            continue;
        }
        let path = entry.path();
        if reject_if_symlink(&path).is_ok() {
            match fs::remove_file(&path) {
                Err(err) if err.kind() != ErrorKind::NotFound => {
                    return Err(AssetError::io(format!("remove {}", path.display()), &err));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Applies `change` when present.
fn apply_change(change: Option<&AssetFileChange>) -> Result<(), AssetError> {
    change.map_or(Ok(()), AssetFileChange::apply)
}

/// In-memory and atomic on-disk registry for modular local custom palettes, ambients, Buddy sprites, and local sprite packs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetRegistry {
    /// Root directory containing `palettes/`, `ambients/`, `buddies/`, `packs/`, and `selections.json` (None for pure in-memory sim).
    root_dir: Option<PathBuf>,
    /// Deterministic sorted map of custom palettes keyed by validated slug ID.
    palettes: BTreeMap<String, CustomPaletteAsset>,
    /// Deterministic sorted map of custom procedural ambients keyed by validated slug ID.
    ambients: BTreeMap<String, CustomAmbientSpec>,
    /// Deterministic sorted map of custom multi-state Buddy assets keyed by validated slug ID.
    buddies: BTreeMap<String, CustomBuddyAsset>,
    /// Deterministic sorted map of local Buddy sprite packs keyed by validated slug ID.
    packs: BTreeMap<String, LocalBuddyPackAsset>,
}

impl Default for AssetRegistry {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl AssetRegistry {
    /// Creates an empty in-memory registry with no disk backing (ideal for `SimControlServer` and unit tests).
    pub fn in_memory() -> Self {
        Self {
            root_dir: None,
            palettes: BTreeMap::new(),
            ambients: BTreeMap::new(),
            buddies: BTreeMap::new(),
            packs: BTreeMap::new(),
        }
    }

    /// Loads all valid custom palettes, ambients, Buddy sprites, and local Buddy packs from `root_dir`,
    /// overlaying canonical `owo/mux/assets` on top of legacy `owo-mux/assets` for 1 release so partial
    /// writes (such as `selections.json`) never hide unmigrated legacy assets (`PROG-074`).
    pub fn load_from_dir(root_dir: &Path) -> Result<Self, AssetError> {
        reject_if_symlink(root_dir)?;
        let mut registry = Self {
            root_dir: Some(root_dir.to_path_buf()),
            palettes: BTreeMap::new(),
            ambients: BTreeMap::new(),
            buddies: BTreeMap::new(),
            packs: BTreeMap::new(),
        };
        if let Some(legacy_dir) = legacy_assets_dir_if_present(root_dir) {
            registry.load_palettes_dir(&legacy_dir.join(PALETTES_SUBDIR))?;
            registry.load_ambients_dir(&legacy_dir.join(AMBIENTS_SUBDIR))?;
            registry.load_buddies_dir(&legacy_dir.join(BUDDIES_SUBDIR))?;
            registry.packs = load_packs_dir(&legacy_dir.join(PACKS_SUBDIR))?;
        }
        registry.load_palettes_dir(&root_dir.join(PALETTES_SUBDIR))?;
        registry.load_ambients_dir(&root_dir.join(AMBIENTS_SUBDIR))?;
        registry.load_buddies_dir(&root_dir.join(BUDDIES_SUBDIR))?;
        for (id, pack) in load_packs_dir(&root_dir.join(PACKS_SUBDIR))? {
            registry.packs.insert(id, pack);
        }
        Ok(registry)
    }

    /// Reads every valid local Buddy sprite pack under `<root_dir>/packs/`, overlaying canonical packs on top
    /// of legacy `owo-mux/assets/packs` for 1 release.
    pub fn scan_packs(
        root_dir: &Path,
    ) -> Result<BTreeMap<String, LocalBuddyPackAsset>, AssetError> {
        reject_if_symlink(root_dir)?;
        let mut packs = match legacy_assets_dir_if_present(root_dir) {
            Some(legacy_dir) => load_packs_dir(&legacy_dir.join(PACKS_SUBDIR))?,
            None => BTreeMap::new(),
        };
        for (id, pack) in load_packs_dir(&root_dir.join(PACKS_SUBDIR))? {
            packs.insert(id, pack);
        }
        Ok(packs)
    }

    /// Swaps in local Buddy sprite packs read by `scan_packs`.
    pub fn replace_packs(&mut self, packs: BTreeMap<String, LocalBuddyPackAsset>) {
        self.packs = packs;
    }

    /// Loads `assets/selections.json` from `root_dir`, falling back for 1 release to the legacy `owo-mux/assets/selections.json`
    /// when canonical `selections.json` is absent, and returning defaults if neither exists (`PROG-074`).
    pub fn load_selections(root_dir: &Path) -> Result<ActiveAssetSelections, AssetError> {
        let path = root_dir.join(SELECTIONS_FILENAME);
        match read_bounded_utf8_file(&path, AssetCategory::Palette, MAX_SELECTIONS_JSON_BYTES) {
            Ok(raw) => ActiveAssetSelections::parse_json(&raw),
            Err(AssetError::Io { .. }) if fs::symlink_metadata(&path).is_err() => {
                if let Some(legacy_root) = legacy_app_support_fallback_path(root_dir) {
                    let legacy_path = legacy_root.join(SELECTIONS_FILENAME);
                    match read_bounded_utf8_file(
                        &legacy_path,
                        AssetCategory::Palette,
                        MAX_SELECTIONS_JSON_BYTES,
                    ) {
                        Ok(raw) => return ActiveAssetSelections::parse_json(&raw),
                        Err(AssetError::Io { .. })
                            if fs::symlink_metadata(&legacy_path).is_err() => {}
                        Err(err) => return Err(err),
                    }
                }
                Ok(ActiveAssetSelections::default())
            }
            Err(err) => Err(err),
        }
    }

    /// Atomically persists active custom palette and workspace Buddy selections to `assets/selections.json`.
    pub fn save_selections(&self, selections: &ActiveAssetSelections) -> Result<(), AssetError> {
        apply_change(self.selections_change(selections)?.as_ref())
    }

    /// Returns the `assets/selections.json` write for `selections` without touching disk (`None` when in-memory).
    pub fn selections_change(
        &self,
        selections: &ActiveAssetSelections,
    ) -> Result<Option<AssetFileChange>, AssetError> {
        let Some(root_dir) = &self.root_dir else {
            return Ok(None);
        };
        let path = root_dir.join(SELECTIONS_FILENAME);
        reject_if_symlink(&path)?;
        Ok(Some(AssetFileChange::Write {
            path,
            payload: selections.to_json_string(),
        }))
    }

    /// Returns the root directory backing this registry, if disk-backed.
    pub fn root_dir(&self) -> Option<&Path> {
        self.root_dir.as_deref()
    }

    /// Returns all registered custom palettes sorted by slug ID.
    pub fn palettes(&self) -> &BTreeMap<String, CustomPaletteAsset> {
        &self.palettes
    }

    /// Looks up a custom palette by slug ID.
    pub fn palette(&self, id: &str) -> Option<&CustomPaletteAsset> {
        self.palettes.get(id)
    }

    /// Returns all registered custom procedural ambients sorted by slug ID.
    pub fn ambients(&self) -> &BTreeMap<String, CustomAmbientSpec> {
        &self.ambients
    }

    /// Looks up a custom procedural ambient by slug ID.
    pub fn ambient(&self, id: &str) -> Option<&CustomAmbientSpec> {
        self.ambients.get(id)
    }

    /// Returns all registered custom Buddy characters sorted by slug ID.
    pub fn buddies(&self) -> &BTreeMap<String, CustomBuddyAsset> {
        &self.buddies
    }

    /// Looks up a custom Buddy character by slug ID.
    pub fn buddy(&self, id: &str) -> Option<&CustomBuddyAsset> {
        self.buddies.get(id)
    }

    /// Returns all discovered local Buddy sprite packs sorted by slug ID (including hidden packs).
    pub fn packs(&self) -> &BTreeMap<String, LocalBuddyPackAsset> {
        &self.packs
    }

    /// Looks up a local Buddy sprite pack by slug ID.
    pub fn pack(&self, id: &str) -> Option<&LocalBuddyPackAsset> {
        self.packs.get(id)
    }

    /// Returns all local Buddy sprite packs currently visible under `easter_egg_unlocked` sorted by slug ID.
    pub fn visible_packs(&self, easter_egg_unlocked: bool) -> Vec<&LocalBuddyPackAsset> {
        self.packs
            .values()
            .filter(|pack| !pack.hidden || easter_egg_unlocked)
            .collect()
    }

    /// Returns all discovered hidden local Buddy sprite packs (`hidden == true`) sorted by slug ID.
    pub fn hidden_packs(&self) -> Vec<&LocalBuddyPackAsset> {
        self.packs.values().filter(|pack| pack.hidden).collect()
    }

    /// Validates and atomically persists a custom palette into `assets/palettes/<id>.json`.
    pub fn save_palette(
        &mut self,
        palette: CustomPaletteAsset,
    ) -> Result<CustomPaletteAsset, AssetError> {
        let (normalized, change) = self.prepare_palette(palette)?;
        apply_change(change.as_ref())?;
        self.palettes
            .insert(normalized.id.clone(), normalized.clone());
        Ok(normalized)
    }

    /// Validates and registers a custom palette now, returning its file write for the caller to apply.
    pub fn stage_palette(
        &mut self,
        palette: CustomPaletteAsset,
    ) -> Result<(CustomPaletteAsset, Option<AssetFileChange>), AssetError> {
        let (normalized, change) = self.prepare_palette(palette)?;
        self.palettes
            .insert(normalized.id.clone(), normalized.clone());
        Ok((normalized, change))
    }

    /// Validates `palette` and builds its `assets/palettes/<id>.json` write without changing anything.
    fn prepare_palette(
        &self,
        palette: CustomPaletteAsset,
    ) -> Result<(CustomPaletteAsset, Option<AssetFileChange>), AssetError> {
        let id = validate_custom_palette_id(&palette.id)?;
        let label = resolve_asset_label(AssetCategory::Palette, &id, Some(&palette.label))?;
        if !self.palettes.contains_key(&id) && self.palettes.len() >= MAX_ASSETS_PER_CATEGORY {
            return Err(AssetError::LimitExceeded {
                category: AssetCategory::Palette,
                max: MAX_ASSETS_PER_CATEGORY,
            });
        }
        let normalized = CustomPaletteAsset {
            id: id.clone(),
            label,
            colors: palette.colors,
        };
        let payload = normalized.to_json_string();
        if payload.len() > MAX_PALETTE_JSON_BYTES {
            return Err(AssetError::PayloadTooLarge {
                category: AssetCategory::Palette,
                max_bytes: MAX_PALETTE_JSON_BYTES,
                actual_bytes: payload.len(),
            });
        }
        let change = match &self.root_dir {
            Some(root_dir) => {
                let path = root_dir.join(PALETTES_SUBDIR).join(format!("{id}.json"));
                reject_if_symlink(&path)?;
                Some(AssetFileChange::Write { path, payload })
            }
            None => None,
        };
        Ok((normalized, change))
    }

    /// Deletes a saved custom palette from memory and `assets/palettes/<id>.json`.
    pub fn delete_palette(&mut self, raw_id: &str) -> Result<CustomPaletteAsset, AssetError> {
        let (existing, change) = self.prepare_palette_removal(raw_id)?;
        apply_change(change.as_ref())?;
        self.palettes.remove(&existing.id);
        Ok(existing)
    }

    /// Unregisters a saved custom palette now, returning its file removal for the caller to apply.
    pub fn stage_palette_removal(
        &mut self,
        raw_id: &str,
    ) -> Result<(CustomPaletteAsset, Option<AssetFileChange>), AssetError> {
        let (existing, change) = self.prepare_palette_removal(raw_id)?;
        self.palettes.remove(&existing.id);
        Ok((existing, change))
    }

    /// Looks up a saved custom palette and builds its file removal without changing anything.
    fn prepare_palette_removal(
        &self,
        raw_id: &str,
    ) -> Result<(CustomPaletteAsset, Option<AssetFileChange>), AssetError> {
        let id = validate_custom_palette_id(raw_id)?;
        let existing = self
            .palettes
            .get(&id)
            .cloned()
            .ok_or_else(|| AssetError::NotFound {
                category: AssetCategory::Palette,
                id: id.clone(),
            })?;
        let change = match &self.root_dir {
            Some(root_dir) => {
                let path = root_dir.join(PALETTES_SUBDIR).join(format!("{id}.json"));
                reject_if_symlink(&path)?;
                Some(AssetFileChange::Remove { path })
            }
            None => None,
        };
        Ok((existing, change))
    }

    /// Validates and atomically persists a custom procedural ambient into `assets/ambients/<id>.json`.
    pub fn save_ambient(
        &mut self,
        spec: CustomAmbientSpec,
    ) -> Result<CustomAmbientSpec, AssetError> {
        let (spec, change) = self.prepare_ambient(spec)?;
        apply_change(change.as_ref())?;
        self.ambients.insert(spec.id.clone(), spec.clone());
        Ok(spec)
    }

    /// Validates and registers a custom procedural ambient now, returning its file write for the caller to apply.
    pub fn stage_ambient(
        &mut self,
        spec: CustomAmbientSpec,
    ) -> Result<(CustomAmbientSpec, Option<AssetFileChange>), AssetError> {
        let (spec, change) = self.prepare_ambient(spec)?;
        self.ambients.insert(spec.id.clone(), spec.clone());
        Ok((spec, change))
    }

    /// Validates `spec` and builds its `assets/ambients/<id>.json` write without changing anything.
    fn prepare_ambient(
        &self,
        mut spec: CustomAmbientSpec,
    ) -> Result<(CustomAmbientSpec, Option<AssetFileChange>), AssetError> {
        spec.validate()?;
        if !self.ambients.contains_key(&spec.id) && self.ambients.len() >= MAX_ASSETS_PER_CATEGORY {
            return Err(AssetError::LimitExceeded {
                category: AssetCategory::Ambient,
                max: MAX_ASSETS_PER_CATEGORY,
            });
        }
        let payload = spec.to_json_string();
        if payload.len() > MAX_AMBIENT_JSON_BYTES {
            return Err(AssetError::PayloadTooLarge {
                category: AssetCategory::Ambient,
                max_bytes: MAX_AMBIENT_JSON_BYTES,
                actual_bytes: payload.len(),
            });
        }
        let change = match &self.root_dir {
            Some(root_dir) => {
                let path = root_dir
                    .join(AMBIENTS_SUBDIR)
                    .join(format!("{}.json", spec.id));
                reject_if_symlink(&path)?;
                Some(AssetFileChange::Write { path, payload })
            }
            None => None,
        };
        Ok((spec, change))
    }

    /// Deletes a saved custom ambient from memory and `assets/ambients/<id>.json`.
    pub fn delete_ambient(&mut self, raw_id: &str) -> Result<CustomAmbientSpec, AssetError> {
        let (existing, change) = self.prepare_ambient_removal(raw_id)?;
        apply_change(change.as_ref())?;
        self.ambients.remove(&existing.id);
        Ok(existing)
    }

    /// Unregisters a saved custom ambient now, returning its file removal for the caller to apply.
    pub fn stage_ambient_removal(
        &mut self,
        raw_id: &str,
    ) -> Result<(CustomAmbientSpec, Option<AssetFileChange>), AssetError> {
        let (existing, change) = self.prepare_ambient_removal(raw_id)?;
        self.ambients.remove(&existing.id);
        Ok((existing, change))
    }

    /// Looks up a saved custom ambient and builds its file removal without changing anything.
    fn prepare_ambient_removal(
        &self,
        raw_id: &str,
    ) -> Result<(CustomAmbientSpec, Option<AssetFileChange>), AssetError> {
        let id = validate_custom_ambient_id(raw_id)?;
        let existing = self
            .ambients
            .get(&id)
            .cloned()
            .ok_or_else(|| AssetError::NotFound {
                category: AssetCategory::Ambient,
                id: id.clone(),
            })?;
        let change = match &self.root_dir {
            Some(root_dir) => {
                let path = root_dir.join(AMBIENTS_SUBDIR).join(format!("{id}.json"));
                reject_if_symlink(&path)?;
                Some(AssetFileChange::Remove { path })
            }
            None => None,
        };
        Ok((existing, change))
    }

    /// Validates and atomically persists a custom Buddy character into `assets/buddies/<id>/`.
    pub fn create_buddy_sprite(
        &mut self,
        raw_id: &str,
        raw_label: Option<String>,
        raw_description: Option<String>,
        raw_states: BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameInput>>,
    ) -> Result<CustomBuddyAsset, AssetError> {
        let (asset, change) =
            self.prepare_buddy_sprite(raw_id, raw_label, raw_description, raw_states)?;
        apply_change(change.as_ref())?;
        self.buddies.insert(asset.id.clone(), asset.clone());
        Ok(asset)
    }

    /// Validates and registers a custom Buddy character now, returning its directory write for the caller to apply.
    pub fn stage_buddy_sprite(
        &mut self,
        raw_id: &str,
        raw_label: Option<String>,
        raw_description: Option<String>,
        raw_states: BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameInput>>,
    ) -> Result<(CustomBuddyAsset, Option<AssetFileChange>), AssetError> {
        let (asset, change) =
            self.prepare_buddy_sprite(raw_id, raw_label, raw_description, raw_states)?;
        self.buddies.insert(asset.id.clone(), asset.clone());
        Ok((asset, change))
    }

    /// Validates a custom Buddy character and builds its `assets/buddies/<id>/` write without changing anything.
    fn prepare_buddy_sprite(
        &self,
        raw_id: &str,
        raw_label: Option<String>,
        raw_description: Option<String>,
        raw_states: BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameInput>>,
    ) -> Result<(CustomBuddyAsset, Option<AssetFileChange>), AssetError> {
        let id = validate_asset_id(raw_id)?;
        let label = resolve_asset_label(AssetCategory::Buddy, &id, raw_label.as_deref())?;
        let description = match raw_description {
            Some(desc) => parse_optional_description(Some(&JsonValue::String(desc)))?,
            None => None,
        };
        if raw_states.is_empty() {
            return Err(AssetError::Validation {
                category: AssetCategory::Buddy,
                message: "buddy sprite must supply at least one state (idle, working, attention, or error)".into(),
            });
        }
        if !self.buddies.contains_key(&id) && self.buddies.len() >= MAX_ASSETS_PER_CATEGORY {
            return Err(AssetError::LimitExceeded {
                category: AssetCategory::Buddy,
                max: MAX_ASSETS_PER_CATEGORY,
            });
        }

        let mut validated_states: BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameData>> =
            BTreeMap::new();
        for (state, inputs) in raw_states {
            if inputs.is_empty() || inputs.len() > MAX_BUDDY_FRAMES_PER_STATE {
                return Err(AssetError::Validation {
                    category: AssetCategory::Buddy,
                    message: format!(
                        "state `{}` must contain 1..={MAX_BUDDY_FRAMES_PER_STATE} frames",
                        state.as_str()
                    ),
                });
            }
            let mut frames = Vec::with_capacity(inputs.len());
            for input in inputs {
                frames.push(input.into_validated_data()?);
            }
            validated_states.insert(state, frames);
        }

        let asset = CustomBuddyAsset {
            id: id.clone(),
            label,
            description,
            states: validated_states,
        };

        let manifest_payload = build_buddy_manifest_json(&asset);
        if manifest_payload.len() > MAX_BUDDY_MANIFEST_JSON_BYTES {
            return Err(AssetError::PayloadTooLarge {
                category: AssetCategory::Buddy,
                max_bytes: MAX_BUDDY_MANIFEST_JSON_BYTES,
                actual_bytes: manifest_payload.len(),
            });
        }

        let change = match &self.root_dir {
            Some(root_dir) => {
                let dir = root_dir.join(BUDDIES_SUBDIR).join(&id);
                reject_if_symlink(&dir)?;
                let mut files: Vec<(String, Vec<u8>)> = asset
                    .states
                    .iter()
                    .flat_map(|(state, frames)| {
                        frames.iter().enumerate().map(move |(idx, frame)| {
                            (
                                format!("{}_{idx}.{}", state.as_str(), frame.extension()),
                                frame.file_bytes().to_vec(),
                            )
                        })
                    })
                    .collect();
                files.push((
                    BUDDY_MANIFEST_FILENAME.to_string(),
                    manifest_payload.into_bytes(),
                ));
                Some(AssetFileChange::WriteDir { dir, files })
            }
            None => None,
        };
        Ok((asset, change))
    }

    /// Deletes a saved custom Buddy character from memory and `assets/buddies/<id>/`.
    pub fn delete_buddy_sprite(&mut self, raw_id: &str) -> Result<CustomBuddyAsset, AssetError> {
        let (existing, change) = self.prepare_buddy_sprite_removal(raw_id)?;
        apply_change(change.as_ref())?;
        self.buddies.remove(&existing.id);
        Ok(existing)
    }

    /// Unregisters a saved custom Buddy character now, returning its directory removal for the caller to apply.
    pub fn stage_buddy_sprite_removal(
        &mut self,
        raw_id: &str,
    ) -> Result<(CustomBuddyAsset, Option<AssetFileChange>), AssetError> {
        let (existing, change) = self.prepare_buddy_sprite_removal(raw_id)?;
        self.buddies.remove(&existing.id);
        Ok((existing, change))
    }

    /// Looks up a saved custom Buddy character and builds its directory removal without changing anything.
    fn prepare_buddy_sprite_removal(
        &self,
        raw_id: &str,
    ) -> Result<(CustomBuddyAsset, Option<AssetFileChange>), AssetError> {
        let id = validate_asset_id(raw_id)?;
        let existing = self
            .buddies
            .get(&id)
            .cloned()
            .ok_or_else(|| AssetError::NotFound {
                category: AssetCategory::Buddy,
                id: id.clone(),
            })?;
        let change = match &self.root_dir {
            Some(root_dir) => {
                let dir = root_dir.join(BUDDIES_SUBDIR).join(&id);
                reject_if_symlink(&dir)?;
                Some(AssetFileChange::RemoveDir { dir })
            }
            None => None,
        };
        Ok((existing, change))
    }

    /// Scans `assets/palettes/` and loads valid `<id>.json` files while skipping corrupt files gracefully.
    fn load_palettes_dir(&mut self, dir: &Path) -> Result<(), AssetError> {
        let entries = match fs::read_dir(dir) {
            Ok(iter) => iter,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(AssetError::io(format!("read {}", dir.display()), &err)),
        };
        for entry in entries {
            let entry =
                entry.map_err(|err| AssetError::io(format!("read {}", dir.display()), &err))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if validate_custom_palette_id(stem).is_err() {
                continue;
            }
            if self.palettes.len() >= MAX_ASSETS_PER_CATEGORY {
                break;
            }
            match CustomPaletteAsset::load_from_path(&path) {
                Ok(palette) if palette.id == stem => {
                    self.palettes.insert(palette.id.clone(), palette);
                }
                Ok(_) | Err(_) => continue,
            }
        }
        Ok(())
    }

    /// Scans `assets/ambients/` and loads valid `<id>.json` files while skipping corrupt files gracefully.
    fn load_ambients_dir(&mut self, dir: &Path) -> Result<(), AssetError> {
        let entries = match fs::read_dir(dir) {
            Ok(iter) => iter,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(AssetError::io(format!("read {}", dir.display()), &err)),
        };
        for entry in entries {
            let entry =
                entry.map_err(|err| AssetError::io(format!("read {}", dir.display()), &err))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if validate_custom_ambient_id(stem).is_err() {
                continue;
            }
            if self.ambients.len() >= MAX_ASSETS_PER_CATEGORY {
                break;
            }
            match CustomAmbientSpec::load_from_path(&path) {
                Ok(spec) if spec.id == stem => {
                    self.ambients.insert(spec.id.clone(), spec);
                }
                Ok(_) | Err(_) => continue,
            }
        }
        Ok(())
    }

    /// Scans `assets/buddies/` and loads valid `<id>/manifest.json` directories while skipping corrupt entries gracefully.
    fn load_buddies_dir(&mut self, dir: &Path) -> Result<(), AssetError> {
        let entries = match fs::read_dir(dir) {
            Ok(iter) => iter,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(AssetError::io(format!("read {}", dir.display()), &err)),
        };
        for entry in entries {
            let entry =
                entry.map_err(|err| AssetError::io(format!("read {}", dir.display()), &err))?;
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if validate_asset_id(name).is_err() {
                continue;
            }
            if self.buddies.len() >= MAX_ASSETS_PER_CATEGORY {
                break;
            }
            if let Ok(buddy) = CustomBuddyAsset::load_from_dir(&path, name) {
                self.buddies.insert(buddy.id.clone(), buddy);
            }
        }
        Ok(())
    }
}

/// Scans `assets/packs/` and loads valid `<id>/pack.json` directories while skipping corrupt or unsafe entries gracefully.
fn load_packs_dir(dir: &Path) -> Result<BTreeMap<String, LocalBuddyPackAsset>, AssetError> {
    let mut packs = BTreeMap::new();
    if reject_if_symlink(dir).is_err() {
        return Ok(packs);
    }
    let entries = match fs::read_dir(dir) {
        Ok(iter) => iter,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(packs),
        Err(err) => return Err(AssetError::io(format!("read {}", dir.display()), &err)),
    };
    let mut candidate_dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| AssetError::io(format!("read {}", dir.display()), &err))?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if validate_asset_id(name).is_err() {
            continue;
        }
        candidate_dirs.push((name.to_string(), path));
    }
    candidate_dirs.sort_by(|(a, _), (b, _)| a.cmp(b));
    for (name, path) in candidate_dirs {
        if packs.len() >= MAX_LOCAL_BUDDY_PACKS {
            break;
        }
        if let Ok(pack) = LocalBuddyPackAsset::load_from_dir(&path, &name) {
            packs.insert(pack.id.clone(), pack);
        }
    }
    Ok(packs)
}

/// Serializes `asset` into its on-disk `manifest.json` representation with trailing newline.
fn build_buddy_manifest_json(asset: &CustomBuddyAsset) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "version".into(),
        JsonValue::Integer(i64::from(ASSET_SCHEMA_VERSION)),
    );
    root.insert("id".into(), JsonValue::String(asset.id.clone()));
    root.insert("label".into(), JsonValue::String(asset.label.clone()));
    root.insert(
        "description".into(),
        match &asset.description {
            Some(desc) => JsonValue::String(desc.clone()),
            None => JsonValue::Null,
        },
    );
    let mut states_obj = BTreeMap::new();
    for (&state, frames) in &asset.states {
        let entries = frames
            .iter()
            .enumerate()
            .map(|(idx, frame)| {
                let (width, height) = frame.dimensions();
                let mut m = BTreeMap::new();
                m.insert(
                    "file".into(),
                    JsonValue::String(format!("{}_{idx}.{}", state.as_str(), frame.extension())),
                );
                m.insert(
                    "format".into(),
                    JsonValue::String(frame.format_str().into()),
                );
                m.insert("width".into(), JsonValue::Integer(i64::from(width)));
                m.insert("height".into(), JsonValue::Integer(i64::from(height)));
                JsonValue::Object(m)
            })
            .collect();
        states_obj.insert(state.as_str().into(), JsonValue::Array(entries));
    }
    root.insert("states".into(), JsonValue::Object(states_obj));
    let mut out = JsonValue::Object(root).to_json_string();
    out.push('\n');
    out
}
