use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::json::{JsonValue, parse_json};

/// Relative path under `$HOME` for the persisted ambient sliver state file on macOS.
pub const DEFAULT_AMBIENT_STATE_RELATIVE_PATH: &str =
    "Library/Application Support/code-buddy/ambient.json";
/// Current schema version written to and accepted from `ambient.json`.
pub const AMBIENT_SCHEMA_VERSION: u32 = 1;
/// Default internal pixel width rendered by the ambient WASM canvas (160 px scales softly across wide bars at low CPU).
pub const AMBIENT_FRAME_WIDTH: usize = 160;
/// Default internal pixel height rendered by the ambient WASM canvas (18 px maps smoothly to the 44 px logical sliver).
pub const AMBIENT_FRAME_HEIGHT: usize = 18;
/// Maximum allowed render width in pixels so the RGBA buffer fits comfortably within 2 WASM linear memory pages.
pub const MAX_AMBIENT_WIDTH: usize = 256;
/// Maximum allowed render height in pixels so the RGBA buffer fits comfortably within 2 WASM linear memory pages.
pub const MAX_AMBIENT_HEIGHT: usize = 64;
/// Calm animation cadence in frames per second (24 FPS stays silky without distracting or burning battery).
pub const AMBIENT_TARGET_FPS: u32 = 24;
/// Milliseconds per frame derived from `AMBIENT_TARGET_FPS` (`1000 / 24 = 41 ms`).
pub const AMBIENT_FRAME_INTERVAL_MS: u32 = 1_000 / AMBIENT_TARGET_FPS;
/// Slow phase speed scaling milliseconds into radians (full primary wave cycle takes ~22 seconds).
pub const AMBIENT_PHASE_SPEED: f32 = 0.000_28;
/// Horizontal aspect multiplier mapping normalized `[0, 1]` sliver coordinates into wide bar space.
const WIDE_BAR_ASPECT: f32 = 4.5;
/// Mathematical constant `pi` in single precision for deterministic native/WASM parity.
const PI: f32 = std::f32::consts::PI;
/// Mathematical constant `2 * pi` in single precision.
const TAU: f32 = std::f32::consts::TAU;
/// Reciprocal `1 / (2 * pi)` used for branchless angle wrapping.
const INV_TAU: f32 = 1.0 / TAU;
/// Mathematical constant `pi / 2` used to express `fast_cos` via `fast_sin`.
const HALF_PI: f32 = std::f32::consts::FRAC_PI_2;
/// Linear coefficient `4 / pi` of the parabolic sine approximation.
const SIN_B: f32 = 4.0 / PI;
/// Quadratic coefficient `-4 / pi^2` of the parabolic sine approximation.
const SIN_C: f32 = -4.0 / (PI * PI);
/// Refinement weight smoothing parabolic sine to `< 0.0012` max error across all angles.
const SIN_P: f32 = 0.225;
/// Opaque alpha byte written to every rendered RGBA pixel.
const OPAQUE_ALPHA: u8 = 255;
/// Number of RGBA bytes per pixel.
const BYTES_PER_PIXEL: usize = 4;
/// Maximum RGB channel scalar for float-to-byte quantization.
const MAX_CHANNEL_F32: f32 = 255.0;
/// Owner-only file permissions (`0o600`) applied to persisted `ambient.json` on Unix.
#[cfg(unix)]
const AMBIENT_FILE_MODE: u32 = 0o600;

/// Monotonic counter keeping atomic temp-file names unique within a process.
static NEXT_AMBIENT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Slow, methodical ambient visualization presets rendered in the top-middle Rust → WASM sliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AmbientPreset {
    /// Slow layered iridescent wave ribbons drifting across a deep indigo horizon.
    #[default]
    AuroraDrift,
    /// Calm low-frequency multi-wave color-field interference.
    LiquidPlasma,
    /// Meditative expanding and contracting concentric geometric lattice.
    BreathingMoire,
    /// Slow glowing organic metaballs gliding smoothly across the bar.
    LavaFlow,
}

impl AmbientPreset {
    /// Canonical ordered list of all built-in ambient presets.
    pub const ALL: [Self; 4] = [
        Self::AuroraDrift,
        Self::LiquidPlasma,
        Self::BreathingMoire,
        Self::LavaFlow,
    ];

    /// Stable numeric preset identifier passed across the JS/WASM boundary (`0..=3`).
    pub const fn id(self) -> u32 {
        match self {
            Self::AuroraDrift => 0,
            Self::LiquidPlasma => 1,
            Self::BreathingMoire => 2,
            Self::LavaFlow => 3,
        }
    }

    /// Resolves a numeric WASM preset identifier (`0..=3`) back to an `AmbientPreset`.
    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::AuroraDrift),
            1 => Some(Self::LiquidPlasma),
            2 => Some(Self::BreathingMoire),
            3 => Some(Self::LavaFlow),
            _ => None,
        }
    }

    /// Stable snake_case identifier persisted in `ambient.json`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::AuroraDrift => "aurora_drift",
            Self::LiquidPlasma => "liquid_plasma",
            Self::BreathingMoire => "breathing_moire",
            Self::LavaFlow => "lava_flow",
        }
    }

    /// Parses a persisted snake_case slug into an `AmbientPreset`.
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim() {
            "aurora_drift" => Some(Self::AuroraDrift),
            "liquid_plasma" => Some(Self::LiquidPlasma),
            "breathing_moire" => Some(Self::BreathingMoire),
            "lava_flow" => Some(Self::LavaFlow),
            _ => None,
        }
    }

    /// Human-readable display name shown in the sliver preset switcher pill.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AuroraDrift => "Aurora Drift",
            Self::LiquidPlasma => "Liquid Plasma",
            Self::BreathingMoire => "Breathing Moiré",
            Self::LavaFlow => "Lava Flow",
        }
    }

    /// Returns the next preset in canonical order, wrapping from `LavaFlow` to `AuroraDrift`.
    pub const fn next(self) -> Self {
        match self {
            Self::AuroraDrift => Self::LiquidPlasma,
            Self::LiquidPlasma => Self::BreathingMoire,
            Self::BreathingMoire => Self::LavaFlow,
            Self::LavaFlow => Self::AuroraDrift,
        }
    }

    /// Returns the previous preset in canonical order, wrapping from `AuroraDrift` to `LavaFlow`.
    pub const fn prev(self) -> Self {
        match self {
            Self::AuroraDrift => Self::LavaFlow,
            Self::LiquidPlasma => Self::AuroraDrift,
            Self::BreathingMoire => Self::LiquidPlasma,
            Self::LavaFlow => Self::BreathingMoire,
        }
    }
}

/// Pure-Rust visibility and preset selection state for the top-middle ambient visualization sliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AmbientSliverState {
    visible: bool,
    preset: AmbientPreset,
}

impl AmbientSliverState {
    /// Constructs an `AmbientSliverState` with explicit visibility and preset.
    pub const fn new(visible: bool, preset: AmbientPreset) -> Self {
        Self { visible, preset }
    }

    /// Returns `true` when the top-middle ambient sliver is shown.
    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    /// Returns the currently selected ambient visualization preset.
    pub const fn preset(&self) -> AmbientPreset {
        self.preset
    }

    /// Toggles sliver visibility and returns the new visibility state.
    pub fn toggle_visible(&mut self) -> bool {
        self.visible = !self.visible;
        self.visible
    }

    /// Explicitly sets sliver visibility.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    /// Selects a specific ambient visualization preset.
    pub fn set_preset(&mut self, preset: AmbientPreset) {
        self.preset = preset;
    }

    /// Advances to the next preset and returns it.
    pub fn next_preset(&mut self) -> AmbientPreset {
        self.preset = self.preset.next();
        self.preset
    }

    /// Steps back to the previous preset and returns it.
    pub fn prev_preset(&mut self) -> AmbientPreset {
        self.preset = self.preset.prev();
        self.preset
    }

    /// Returns `true` only when the sliver is both visible and the host window is active.
    pub const fn should_animate(&self, window_is_active: bool) -> bool {
        self.visible && window_is_active
    }
}

/// Typed domain errors returned while loading, parsing, or atomically saving `ambient.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmbientPersistenceError {
    /// Input JSON was malformed or violated the `ambient.json` schema.
    Parse(String),
    /// Schema `version` number is not supported by this build.
    UnsupportedVersion(u64),
    /// Filesystem I/O failed while reading or atomically writing `ambient.json`.
    Io { context: String, message: String },
}

impl AmbientPersistenceError {
    fn io(context: impl Into<String>, err: &std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for AmbientPersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(message) => write!(f, "invalid ambient.json: {message}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported ambient.json schema version {version}")
            }
            Self::Io { context, message } => {
                write!(f, "ambient.json I/O failed ({context}): {message}")
            }
        }
    }
}

impl std::error::Error for AmbientPersistenceError {}

/// Computes the canonical macOS Application Support path for `ambient.json` under `home_dir`.
pub fn default_ambient_state_path(home_dir: &Path) -> PathBuf {
    home_dir.join(DEFAULT_AMBIENT_STATE_RELATIVE_PATH)
}

/// Serializes `state` into compact RFC 8259 JSON with a trailing newline.
pub fn serialize_ambient_state(state: &AmbientSliverState) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "version".into(),
        JsonValue::Integer(i64::from(AMBIENT_SCHEMA_VERSION)),
    );
    root.insert("visible".into(), JsonValue::Bool(state.is_visible()));
    root.insert(
        "preset".into(),
        JsonValue::String(state.preset().slug().to_string()),
    );
    let mut serialized = JsonValue::Object(root).to_json_string();
    serialized.push('\n');
    serialized
}

/// Parses and validates an `ambient.json` document into an `AmbientSliverState`.
pub fn parse_ambient_state(input: &str) -> Result<AmbientSliverState, AmbientPersistenceError> {
    let parsed =
        parse_json(input).map_err(|err| AmbientPersistenceError::Parse(err.to_string()))?;
    let Some(root) = parsed.as_object() else {
        return Err(AmbientPersistenceError::Parse(
            "root value must be a JSON object".into(),
        ));
    };

    let version = root
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| {
            AmbientPersistenceError::Parse("missing or invalid integer `version` field".into())
        })?;
    if version != u64::from(AMBIENT_SCHEMA_VERSION) {
        return Err(AmbientPersistenceError::UnsupportedVersion(version));
    }

    let visible = match root.get("visible") {
        Some(JsonValue::Bool(flag)) => *flag,
        _ => {
            return Err(AmbientPersistenceError::Parse(
                "missing or invalid boolean `visible` field".into(),
            ));
        }
    };

    let preset_slug = root
        .get("preset")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            AmbientPersistenceError::Parse("missing or invalid string `preset` field".into())
        })?;
    let preset = AmbientPreset::from_slug(preset_slug).ok_or_else(|| {
        AmbientPersistenceError::Parse(format!("unknown ambient preset `{preset_slug}`"))
    })?;

    Ok(AmbientSliverState::new(visible, preset))
}

/// Loads and parses `ambient.json`, returning `Ok(None)` when the file does not exist (`PROG-074`).
pub fn load_ambient_state(
    path: &Path,
) -> Result<Option<AmbientSliverState>, AmbientPersistenceError> {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AmbientPersistenceError::io(
                format!("read {}", path.display()),
                &err,
            ));
        }
    };
    parse_ambient_state(&raw).map(Some)
}

/// Writes `state` atomically to `path` via a same-directory temporary file (`0o600`), `sync_all`, and `rename`.
pub fn save_ambient_state_atomic(
    path: &Path,
    state: &AmbientSliverState,
) -> Result<(), AmbientPersistenceError> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| AmbientPersistenceError::Io {
            context: format!("resolve parent of {}", path.display()),
            message: "ambient state path has no parent directory".into(),
        })?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| AmbientPersistenceError::Io {
            context: format!("resolve file name of {}", path.display()),
            message: "ambient state path has no valid file name".into(),
        })?;
    fs::create_dir_all(parent)
        .map_err(|err| AmbientPersistenceError::io(format!("create {}", parent.display()), &err))?;

    let seq = NEXT_AMBIENT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let payload = serialize_ambient_state(state);

    let mut open_options = OpenOptions::new();
    open_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        open_options.mode(AMBIENT_FILE_MODE);
    }
    let mut file = open_options.open(&tmp_path).map_err(|err| {
        AmbientPersistenceError::io(format!("create temp {}", tmp_path.display()), &err)
    })?;

    let write_result = (|| -> Result<(), AmbientPersistenceError> {
        file.write_all(payload.as_bytes()).map_err(|err| {
            AmbientPersistenceError::io(format!("write temp {}", tmp_path.display()), &err)
        })?;
        file.sync_all().map_err(|err| {
            AmbientPersistenceError::io(format!("sync temp {}", tmp_path.display()), &err)
        })?;
        drop(file);
        fs::rename(&tmp_path, path).map_err(|err| {
            AmbientPersistenceError::io(
                format!("rename {} -> {}", tmp_path.display(), path.display()),
                &err,
            )
        })
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

/// Branchless parabolic sine approximation matching the embedded WebAssembly shader bit-for-bit.
pub fn fast_sin(x: f32) -> f32 {
    let wrapped_turns = x * INV_TAU;
    let centered_turns = wrapped_turns - (wrapped_turns + 0.5).floor();
    let angle = centered_turns * TAU;
    let rough = SIN_B * angle + SIN_C * angle * angle.abs();
    SIN_P * (rough * rough.abs() - rough) + rough
}

/// Cosine built on `fast_sin` for exact native/WASM parity.
fn fast_cos(x: f32) -> f32 {
    fast_sin(x + HALF_PI)
}

/// Clamps a normalized color channel into `[0.0, 1.0]` and quantizes to `0..=255`.
fn channel_to_u8(value: f32) -> u8 {
    let clamped = value.clamp(0.0, 1.0);
    (clamped * MAX_CHANNEL_F32) as u8
}

/// Renders one RGBA pixel for `preset` at `(x, y)` inside a `width x height` frame at `phase_ms`.
///
/// Mirrors the exact `f32` shader math compiled into `assets/ambient-wasm/module.wasm`.
pub fn render_ambient_pixel(
    preset: AmbientPreset,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    phase_ms: u64,
) -> [u8; 4] {
    if width == 0 || height == 0 {
        return [9, 13, 26, OPAQUE_ALPHA];
    }
    let u = (x as f32 + 0.5) / (width as f32);
    let v = (y as f32 + 0.5) / (height as f32);
    let ax = u * WIDE_BAR_ASPECT;
    let t = ((phase_ms % 3_600_000) as f32) * AMBIENT_PHASE_SPEED;

    let (r, g, b) = match preset {
        AmbientPreset::AuroraDrift => render_aurora_drift(u, v, t),
        AmbientPreset::LiquidPlasma => render_liquid_plasma(ax, v, t),
        AmbientPreset::BreathingMoire => render_breathing_moire(ax, v, t),
        AmbientPreset::LavaFlow => render_lava_flow(ax, v, t),
    };

    [
        channel_to_u8(r),
        channel_to_u8(g),
        channel_to_u8(b),
        OPAQUE_ALPHA,
    ]
}

/// Renders a complete RGBA frame into `out_rgba`, returning the byte count written or `None` if invalid.
pub fn render_ambient_frame(
    preset: AmbientPreset,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_rgba: &mut [u8],
) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_AMBIENT_WIDTH || height > MAX_AMBIENT_HEIGHT {
        return None;
    }
    let pixel_count = width.checked_mul(height)?;
    let byte_count = pixel_count.checked_mul(BYTES_PER_PIXEL)?;
    if out_rgba.len() < byte_count {
        return None;
    }

    for y in 0..height {
        for x in 0..width {
            let rgba = render_ambient_pixel(preset, x, y, width, height, phase_ms);
            let offset = (y * width + x) * BYTES_PER_PIXEL;
            out_rgba[offset..offset + BYTES_PER_PIXEL].copy_from_slice(&rgba);
        }
    }
    Some(byte_count)
}

/// Aurora Drift: slow layered iridescent wave ribbons across a deep indigo canvas.
fn render_aurora_drift(u: f32, v: f32, t: f32) -> (f32, f32, f32) {
    let w1 = 0.50 + 0.24 * fast_sin(u * 4.8 + t * 0.70) + 0.12 * fast_sin(u * 9.2 - t * 0.45);
    let w2 = 0.52 + 0.22 * fast_sin(u * 3.6 - t * 0.55 + 1.9) + 0.10 * fast_cos(u * 7.5 + t * 0.35);
    let w3 = 0.48 + 0.20 * fast_cos(u * 5.4 + t * 0.40 + 3.7);

    let d1 = v - w1;
    let d2 = v - w2;
    let d3 = v - w3;

    let g1 = 1.0 / (1.0 + 28.0 * d1 * d1);
    let g2 = 1.0 / (1.0 + 24.0 * d2 * d2);
    let g3 = 1.0 / (1.0 + 32.0 * d3 * d3);
    let shimmer = 0.5 + 0.5 * fast_sin(u * 3.0 + t * 0.30);

    let r = 0.04 + 0.10 * g1 + 0.36 * g2 * shimmer + 0.42 * g3 * (1.0 - 0.4 * shimmer);
    let g = 0.06 + 0.58 * g1 + 0.34 * g2 + 0.14 * g3;
    let b = 0.11 + 0.42 * g1 + 0.56 * g2 + 0.48 * g3;
    (r, g, b)
}

/// Liquid Plasma: calm low-frequency multi-wave color-field interference.
fn render_liquid_plasma(ax: f32, v: f32, t: f32) -> (f32, f32, f32) {
    let p1 = fast_sin(ax * 1.15 + t * 0.65);
    let p2 = fast_sin(v * 3.2 - t * 0.52 + 0.7 * fast_sin(ax * 0.60 + t * 0.30));
    let p3 = fast_sin(ax * 0.80 + v * 1.80 + t * 0.42);
    let dx = ax - 2.25;
    let dy = v * 2.20 - 1.10;
    let p4 = fast_sin((dx * dx + dy * dy).sqrt() * 2.40 - t * 0.60);
    let field = (p1 + p2 + p3 + p4) * 0.25;
    let angle = field * PI;

    let r = 0.26 + 0.26 * fast_sin(angle + 0.40);
    let g = 0.28 + 0.26 * fast_sin(angle + 2.35);
    let b = 0.42 + 0.30 * fast_sin(angle + 4.10);
    (r, g, b)
}

/// Breathing Moiré: meditative expanding and contracting geometric interference lattice.
fn render_breathing_moire(ax: f32, v: f32, t: f32) -> (f32, f32, f32) {
    let breath = 1.0 + 0.22 * fast_sin(t * 0.55);
    let cx1 = 1.45 + 0.55 * fast_sin(t * 0.31);
    let cy1 = 0.50 + 0.18 * fast_cos(t * 0.27);
    let cx2 = 3.05 + 0.55 * fast_cos(t * 0.29);
    let cy2 = 0.50 + 0.18 * fast_sin(t * 0.23);

    let dx1 = ax - cx1;
    let dy1 = (v - cy1) * 1.6;
    let d1 = (dx1 * dx1 + dy1 * dy1).sqrt();

    let dx2 = ax - cx2;
    let dy2 = (v - cy2) * 1.6;
    let d2 = (dx2 * dx2 + dy2 * dy2).sqrt();

    let r1 = fast_sin(d1 * 11.0 * breath - t * 0.85);
    let r2 = fast_sin(d2 * 11.0 * breath + t * 0.75);
    let lat = fast_sin((ax * 3.5 + v * 3.5) * breath + t * 0.40)
        * fast_sin((ax * 3.5 - v * 3.5) * breath - t * 0.35);

    let moire = 0.5 + 0.5 * (0.45 * r1 * r2 + 0.35 * ((r1 + r2) * 0.5) + 0.20 * lat);
    let glow = moire * moire;

    let r = 0.06 + 0.22 * moire + 0.24 * glow;
    let g = 0.10 + 0.40 * moire + 0.28 * glow;
    let b = 0.18 + 0.46 * moire + 0.26 * glow;
    (r, g, b)
}

/// Lava Flow: slow glowing organic metaballs drifting along gentle Lissajous paths.
fn render_lava_flow(ax: f32, v: f32, t: f32) -> (f32, f32, f32) {
    let b0x = 0.90 + 0.75 * fast_sin(t * 0.37);
    let b0y = 0.50 + 0.26 * fast_cos(t * 0.43);
    let b1x = 1.90 + 0.85 * fast_cos(t * 0.31 + 1.1);
    let b1y = 0.50 + 0.28 * fast_sin(t * 0.39 + 0.5);
    let b2x = 2.90 + 0.80 * fast_sin(t * 0.29 + 2.4);
    let b2y = 0.50 + 0.25 * fast_cos(t * 0.35 + 1.8);
    let b3x = 3.70 + 0.65 * fast_cos(t * 0.41 + 3.8);
    let b3y = 0.50 + 0.24 * fast_sin(t * 0.33 + 2.9);

    let f0 = 0.13 / ((ax - b0x) * (ax - b0x) + (v - b0y) * (v - b0y) + 0.045);
    let f1 = 0.15 / ((ax - b1x) * (ax - b1x) + (v - b1y) * (v - b1y) + 0.045);
    let f2 = 0.14 / ((ax - b2x) * (ax - b2x) + (v - b2y) * (v - b2y) + 0.045);
    let f3 = 0.12 / ((ax - b3x) * (ax - b3x) + (v - b3y) * (v - b3y) + 0.045);

    let field = f0 + f1 + f2 + f3;
    let heat = ((field - 0.55) * 0.58).clamp(0.0, 1.0);
    let core = ((field - 1.55) * 0.75).clamp(0.0, 1.0);

    let r = 0.08 + 0.68 * heat + 0.22 * core;
    let g = 0.04 + 0.22 * heat * heat + 0.52 * core;
    let b = 0.12 + 0.28 * heat * (1.0 - 0.65 * core) + 0.14 * core;
    (r, g, b)
}
