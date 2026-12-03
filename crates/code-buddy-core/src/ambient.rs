use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::json::{JsonValue, parse_json};
use crate::session_persistence::write_text_file_atomic;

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
/// Millisecond wrap period (1 hour) preventing single-precision phase drift during long sessions.
const PHASE_WRAP_MS: u64 = 3_600_000;
/// Fallback deep-indigo pixel returned when `render_ambient_pixel` receives degenerate zero dimensions.
const FALLBACK_PIXEL_RGBA: [u8; 4] = [9, 13, 26, OPAQUE_ALPHA];

/// Slow, methodical ambient visualization presets rendered in the top-middle native GPUI bar.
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
    /// Deep underwater caustic scene with swaying kelp, colorful swimming fish, bubbles, and periodic marine events.
    Aquarium,
    /// Cosmic nebula drift with multi-layer twinkling stars, drifting ringed planet and moon, and periodic shooting stars.
    Space,
}

impl AmbientPreset {
    /// Canonical ordered list of all built-in ambient presets.
    pub const ALL: [Self; 6] = [
        Self::AuroraDrift,
        Self::LiquidPlasma,
        Self::BreathingMoire,
        Self::LavaFlow,
        Self::Aquarium,
        Self::Space,
    ];

    /// Stable numeric preset identifier (`0..=5`, with `0..=3` matching the legacy WASM bundle).
    pub const fn id(self) -> u32 {
        match self {
            Self::AuroraDrift => 0,
            Self::LiquidPlasma => 1,
            Self::BreathingMoire => 2,
            Self::LavaFlow => 3,
            Self::Aquarium => 4,
            Self::Space => 5,
        }
    }

    /// Resolves a numeric preset identifier (`0..=5`) back to an `AmbientPreset`.
    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::AuroraDrift),
            1 => Some(Self::LiquidPlasma),
            2 => Some(Self::BreathingMoire),
            3 => Some(Self::LavaFlow),
            4 => Some(Self::Aquarium),
            5 => Some(Self::Space),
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
            Self::Aquarium => "aquarium",
            Self::Space => "space",
        }
    }

    /// Parses a persisted snake_case slug into an `AmbientPreset`.
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim() {
            "aurora_drift" => Some(Self::AuroraDrift),
            "liquid_plasma" => Some(Self::LiquidPlasma),
            "breathing_moire" => Some(Self::BreathingMoire),
            "lava_flow" => Some(Self::LavaFlow),
            "aquarium" => Some(Self::Aquarium),
            "space" => Some(Self::Space),
            _ => None,
        }
    }

    /// Human-readable display name shown in the ambient popover and Settings picker.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AuroraDrift => "Aurora Drift",
            Self::LiquidPlasma => "Liquid Plasma",
            Self::BreathingMoire => "Breathing Moiré",
            Self::LavaFlow => "Lava Flow",
            Self::Aquarium => "Aquarium",
            Self::Space => "Space",
        }
    }

    /// Returns the next preset in canonical order, wrapping from `Space` to `AuroraDrift`.
    pub const fn next(self) -> Self {
        match self {
            Self::AuroraDrift => Self::LiquidPlasma,
            Self::LiquidPlasma => Self::BreathingMoire,
            Self::BreathingMoire => Self::LavaFlow,
            Self::LavaFlow => Self::Aquarium,
            Self::Aquarium => Self::Space,
            Self::Space => Self::AuroraDrift,
        }
    }

    /// Returns the previous preset in canonical order, wrapping from `AuroraDrift` to `Space`.
    pub const fn prev(self) -> Self {
        match self {
            Self::AuroraDrift => Self::Space,
            Self::LiquidPlasma => Self::AuroraDrift,
            Self::BreathingMoire => Self::LiquidPlasma,
            Self::LavaFlow => Self::BreathingMoire,
            Self::Aquarium => Self::LavaFlow,
            Self::Space => Self::Aquarium,
        }
    }
}

/// Pure-Rust visibility and preset selection state for the top-middle ambient visualization sliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AmbientSliverState {
    /// Whether the top-middle ambient sliver is currently visible (defaults `false` for zero startup WebKit cost).
    visible: bool,
    /// Currently selected slow ambient preset persisted across restarts.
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
    Io {
        /// Short operation label identifying which filesystem step failed.
        context: String,
        /// Underlying OS error string captured for user/log display.
        message: String,
    },
}

impl AmbientPersistenceError {
    /// Constructs an `Io` error from a step label and underlying `std::io::Error`.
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
    let payload = serialize_ambient_state(state);
    write_text_file_atomic(path, &payload)
        .map_err(|(context, err)| AmbientPersistenceError::io(context, &err))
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

/// Converts milliseconds into wrapped seconds in single precision (`1 / 1000` scales integer `phase_ms` to SI seconds).
const MS_TO_SECS: f32 = 0.001;
/// Number of swaying kelp stalks rooted along the Aquarium seabed (7 balances foliage rhythm across the 8.9:1 wide bar without crowding fish).
const AQUARIUM_KELP_COUNT: usize = 7;
/// Number of persistent colorful fish swimming at varied depths in Aquarium (5 distinct palettes stay legible at 160x18 without clutter).
const AQUARIUM_FISH_COUNT: usize = 5;
/// Number of steady ambient rising bubbles in Aquarium (6 evenly distributed columns keep continuous gentle motion).
const AQUARIUM_BUBBLE_COUNT: usize = 6;
/// Number of silvery minnows in each periodic Aquarium darting school event (5 forms a crisp staggered V-formation).
const AQUARIUM_MINNOW_COUNT: usize = 5;
/// Number of bright bubbles in each periodic Aquarium seabed bubble burst event (5 creates a recognizable rising cluster without blinding the bar).
const AQUARIUM_BURST_BUBBLE_COUNT: usize = 5;
/// Repeat period in milliseconds for the periodic Aquarium darting minnow school event (14 s makes crossings feel occasional and unhurried).
const AQUARIUM_SCHOOL_PERIOD_MS: u64 = 14_000;
/// Active duration in milliseconds of each Aquarium minnow school crossing (5.2 s gives a brisk yet calm glide across the full bar width).
const AQUARIUM_SCHOOL_DURATION_MS: u64 = 5_200;
/// Repeat period in milliseconds for the periodic Aquarium bubble burst event (11 s is coprime to 14 s so school and burst events weave naturally).
const AQUARIUM_BURST_PERIOD_MS: u64 = 11_000;
/// Cycle offset in milliseconds when each Aquarium bubble burst begins (3.5 s staggers the first burst clear of the initial school entry).
const AQUARIUM_BURST_START_MS: u64 = 3_500;
/// Active duration in milliseconds of each Aquarium bubble burst rise (4 s lets staggered seabed bubbles rise and fade smoothly).
const AQUARIUM_BURST_DURATION_MS: u64 = 4_000;
/// Number of multi-layer parallax twinkling stars in Space (22 populates all 3 depth layers across the 8.9:1 bar while keeping per-pixel cost tiny).
const SPACE_STAR_COUNT: usize = 22;
/// Repeat period in milliseconds for the periodic Space shooting-star / comet streak event (9 s keeps comets surprising yet regular).
const SPACE_COMET_PERIOD_MS: u64 = 9_000;
/// Cycle offset in milliseconds when each Space comet streak starts (1.8 s lets the quiet starfield settle before the first streak).
const SPACE_COMET_START_MS: u64 = 1_800;
/// Active duration in milliseconds of each Space comet streak crossing (2 s draws a graceful visible arc with smooth fade-in and fade-out).
const SPACE_COMET_DURATION_MS: u64 = 2_000;
/// Horizontal off-screen margin on each side of the Space starfield wrap span (0.25 exceeds the max star halo radius 0.206 so stars glide off smoothly).
const SPACE_STAR_WRAP_MARGIN: f32 = 0.25;
/// Horizontal seabed vent anchors cycled by periodic Aquarium bubble bursts (4 spread anchors avoid repeating the same spot back-to-back).
const AQUARIUM_BURST_VENT_ANCHORS: [f32; 4] = [0.22, 0.54, 0.79, 0.36];
/// Normalized horizontal entry anchors cycled by periodic Space comet streaks (4 spread anchors vary trajectories across the bar).
const SPACE_COMET_START_ANCHORS: [f32; 4] = [0.16, 0.42, 0.08, 0.56];

/// Linearly blends `top` over `base` by `alpha` clamped to `[0.0, 1.0]`.
#[inline]
fn lerp_rgb(base: (f32, f32, f32), top: (f32, f32, f32), alpha: f32) -> (f32, f32, f32) {
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    (
        base.0 * inv + top.0 * a,
        base.1 * inv + top.1 * a,
        base.2 * inv + top.2 * a,
    )
}

/// Adds weighted `glow` RGB energy into `base`.
#[inline]
fn add_rgb(base: (f32, f32, f32), glow: (f32, f32, f32), weight: f32) -> (f32, f32, f32) {
    let w = weight.max(0.0);
    (
        base.0 + glow.0 * w,
        base.1 + glow.1 * w,
        base.2 + glow.2 * w,
    )
}

/// Hermite smoothstep mapping `x` across `[edge0, edge1]` into `[0.0, 1.0]`.
#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() <= f32::EPSILON {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Wraps `value` cleanly into `[0.0, span)` without negative remainders.
#[inline]
fn wrap_positive(value: f32, span: f32) -> f32 {
    if span <= f32::EPSILON {
        return 0.0;
    }
    value - (value / span).floor() * span
}

/// Stack-only precomputed frame state for one preset, avoiding heap allocations across pixel loops.
#[derive(Clone, Copy)]
enum PreparedPresetFrame {
    /// Aurora Drift shader phase in radians.
    AuroraDrift(f32),
    /// Liquid Plasma shader phase in radians.
    LiquidPlasma(f32),
    /// Breathing Moiré shader phase in radians.
    BreathingMoire(f32),
    /// Lava Flow shader phase in radians.
    LavaFlow(f32),
    /// Precomputed Aquarium entities and periodic events for this frame.
    Aquarium(AquariumFrame),
    /// Precomputed Space entities and periodic comet streak for this frame.
    Space(SpaceFrame),
}

impl PreparedPresetFrame {
    /// Precomputes stack-only frame parameters once per frame for `preset` and `phase_ms`.
    fn new(preset: AmbientPreset, width: usize, height: usize, phase_ms: u64) -> Self {
        let wrapped_ms = phase_ms % PHASE_WRAP_MS;
        let t = (wrapped_ms as f32) * AMBIENT_PHASE_SPEED;
        let aspect = (width as f32) / (height as f32);
        match preset {
            AmbientPreset::AuroraDrift => Self::AuroraDrift(t),
            AmbientPreset::LiquidPlasma => Self::LiquidPlasma(t),
            AmbientPreset::BreathingMoire => Self::BreathingMoire(t),
            AmbientPreset::LavaFlow => Self::LavaFlow(t),
            AmbientPreset::Aquarium => Self::Aquarium(AquariumFrame::new(phase_ms, aspect)),
            AmbientPreset::Space => Self::Space(SpaceFrame::new(phase_ms, aspect)),
        }
    }

    /// Evaluates one RGBA pixel at `(x, y)` inside a `width x height` frame using precomputed state.
    #[inline]
    fn pixel_rgba(&self, x: usize, y: usize, width: usize, height: usize) -> [u8; 4] {
        let u = (x as f32 + 0.5) / (width as f32);
        let v = (y as f32 + 0.5) / (height as f32);
        let (r, g, b) = match *self {
            Self::AuroraDrift(t) => render_aurora_drift(u, v, t),
            Self::LiquidPlasma(t) => render_liquid_plasma(u * WIDE_BAR_ASPECT, v, t),
            Self::BreathingMoire(t) => render_breathing_moire(u * WIDE_BAR_ASPECT, v, t),
            Self::LavaFlow(t) => render_lava_flow(u * WIDE_BAR_ASPECT, v, t),
            Self::Aquarium(ref frame) => render_aquarium_pixel(u * frame.aspect, v, frame),
            Self::Space(ref frame) => render_space_pixel(u * frame.aspect, v, frame),
        };
        [
            channel_to_u8(r),
            channel_to_u8(g),
            channel_to_u8(b),
            OPAQUE_ALPHA,
        ]
    }
}

/// Renders one RGBA pixel for `preset` at `(x, y)` inside a `width x height` frame at `phase_ms`.
///
/// Mirrors the exact `f32` shader math compiled into `assets/ambient-wasm/module.wasm` for presets `0..=3`,
/// and shares the exact stack-only frame state used by `render_ambient_frame` for `Aquarium` and `Space`.
pub fn render_ambient_pixel(
    preset: AmbientPreset,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    phase_ms: u64,
) -> [u8; 4] {
    if width == 0 || height == 0 {
        return FALLBACK_PIXEL_RGBA;
    }
    let prepared = PreparedPresetFrame::new(preset, width, height, phase_ms);
    prepared.pixel_rgba(x, y, width, height)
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

    let prepared = PreparedPresetFrame::new(preset, width, height, phase_ms);
    for y in 0..height {
        for x in 0..width {
            let rgba = prepared.pixel_rgba(x, y, width, height);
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

/// Static configuration for one rooted kelp stalk along the Aquarium seabed.
#[derive(Clone, Copy)]
struct KelpSpec {
    /// Normalized horizontal root anchor in `[0.0, 1.0]`.
    anchor_u: f32,
    /// Stalk height in normalized vertical coordinates (`0.0..=1.0`).
    height: f32,
    /// Half-width of the kelp frond at its base in aspect-scaled units.
    half_width: f32,
    /// Sway oscillation angular velocity in radians per second.
    sway_speed: f32,
    /// Initial phase offset in radians.
    phase: f32,
    /// Green luminance tint distinguishing foreground and background stalks.
    tint: f32,
}

/// Precomputed per-frame state for one swimming fish in Aquarium.
#[derive(Clone, Copy)]
struct AquariumFish {
    /// Horizontal center in aspect-scaled bar space.
    cx: f32,
    /// Vertical center in `[0.0, 1.0]`.
    cy: f32,
    /// Body horizontal semi-axis in aspect-scaled units.
    rx: f32,
    /// Body vertical semi-axis in normalized vertical units.
    ry: f32,
    /// Travel direction (`+1.0` swims right, `-1.0` swims left).
    dir: f32,
    /// Instantaneous tail wag offset for this frame.
    tail_wag: f32,
    /// Primary body RGB color.
    body_rgb: (f32, f32, f32),
    /// Accent stripe and fin RGB color.
    stripe_rgb: (f32, f32, f32),
}

/// Precomputed per-frame position and radius of one rising bubble in Aquarium.
#[derive(Clone, Copy)]
struct AquariumBubble {
    /// Horizontal center in aspect-scaled bar space.
    cx: f32,
    /// Vertical center in `[0.0, 1.0]`.
    cy: f32,
    /// Outer bubble radius in aspect-scaled units.
    radius: f32,
    /// Alpha visibility weight in `[0.0, 1.0]`.
    alpha: f32,
}

/// Precomputed per-frame state for one silvery minnow in the periodic darting school event.
#[derive(Clone, Copy)]
struct AquariumMinnow {
    /// Horizontal center in aspect-scaled bar space.
    cx: f32,
    /// Vertical center in `[0.0, 1.0]`.
    cy: f32,
    /// Travel direction (`+1.0` right, `-1.0` left).
    dir: f32,
    /// Envelope fade factor in `[0.0, 1.0]`.
    alpha: f32,
}

/// Precomputed stack-only scene snapshot for one Aquarium frame.
#[derive(Clone, Copy)]
struct AquariumFrame {
    /// Wrapped animation clock in seconds.
    secs: f32,
    /// Frame width-to-height aspect ratio (`width / height`).
    aspect: f32,
    /// Horizontal kelp root positions in aspect-scaled space.
    kelp_x: [f32; AQUARIUM_KELP_COUNT],
    /// Active swimming fish poses for this frame.
    fish: [AquariumFish; AQUARIUM_FISH_COUNT],
    /// Active steady ambient rising bubbles for this frame.
    bubbles: [AquariumBubble; AQUARIUM_BUBBLE_COUNT],
    /// Whether the periodic darting minnow school event is visible on this frame.
    school_active: bool,
    /// Precomputed minnow poses for the active school event.
    minnows: [AquariumMinnow; AQUARIUM_MINNOW_COUNT],
    /// Whether the periodic seabed bubble burst event is visible on this frame.
    burst_active: bool,
    /// Precomputed burst bubbles rising from the active seabed vent.
    burst_bubbles: [AquariumBubble; AQUARIUM_BURST_BUBBLE_COUNT],
}

/// Rooted kelp blades distributed across the Aquarium bar.
const AQUARIUM_KELP_SPECS: [KelpSpec; AQUARIUM_KELP_COUNT] = [
    KelpSpec {
        anchor_u: 0.05,
        height: 0.62,
        half_width: 0.075,
        sway_speed: 1.05,
        phase: 0.2,
        tint: 0.85,
    },
    KelpSpec {
        anchor_u: 0.14,
        height: 0.46,
        half_width: 0.065,
        sway_speed: 1.32,
        phase: 1.4,
        tint: 1.05,
    },
    KelpSpec {
        anchor_u: 0.28,
        height: 0.56,
        half_width: 0.070,
        sway_speed: 0.94,
        phase: 2.7,
        tint: 0.92,
    },
    KelpSpec {
        anchor_u: 0.47,
        height: 0.42,
        half_width: 0.060,
        sway_speed: 1.18,
        phase: 3.9,
        tint: 0.80,
    },
    KelpSpec {
        anchor_u: 0.66,
        height: 0.60,
        half_width: 0.072,
        sway_speed: 1.02,
        phase: 5.1,
        tint: 1.08,
    },
    KelpSpec {
        anchor_u: 0.81,
        height: 0.48,
        half_width: 0.062,
        sway_speed: 1.26,
        phase: 0.9,
        tint: 0.90,
    },
    KelpSpec {
        anchor_u: 0.94,
        height: 0.58,
        half_width: 0.074,
        sway_speed: 0.98,
        phase: 2.1,
        tint: 1.00,
    },
];

/// Static specification for one persistent colorful swimming fish in Aquarium.
#[derive(Clone, Copy)]
struct FishSpec {
    /// Initial horizontal fraction across the wrap span in `[0.0, 1.0]`.
    start_u: f32,
    /// Baseline vertical swim depth in `[0.0, 1.0]`.
    base_y: f32,
    /// Body horizontal semi-axis in aspect-scaled units.
    rx: f32,
    /// Body vertical semi-axis in normalized vertical units.
    ry: f32,
    /// Horizontal swim speed in aspect-scaled units per second.
    speed: f32,
    /// Travel direction (`+1.0` swims right, `-1.0` swims left).
    dir: f32,
    /// Initial bob and tail-wag phase offset in radians.
    phase: f32,
    /// Primary body RGB color.
    body_rgb: (f32, f32, f32),
    /// Accent stripe and tail RGB color.
    stripe_rgb: (f32, f32, f32),
}

/// Persistent colorful swimming fish distributed across depths and speeds in Aquarium.
const AQUARIUM_FISH_SPECS: [FishSpec; AQUARIUM_FISH_COUNT] = [
    FishSpec {
        start_u: 0.15,
        base_y: 0.34,
        rx: 0.24,
        ry: 0.115,
        speed: 0.32,
        dir: 1.0,
        phase: 0.4,
        body_rgb: (0.96, 0.44, 0.16),
        stripe_rgb: (0.98, 0.95, 0.90),
    },
    FishSpec {
        start_u: 0.52,
        base_y: 0.56,
        rx: 0.21,
        ry: 0.105,
        speed: 0.26,
        dir: -1.0,
        phase: 1.9,
        body_rgb: (0.95, 0.78, 0.18),
        stripe_rgb: (0.24, 0.42, 0.88),
    },
    FishSpec {
        start_u: 0.82,
        base_y: 0.28,
        rx: 0.17,
        ry: 0.090,
        speed: 0.39,
        dir: -1.0,
        phase: 3.2,
        body_rgb: (0.18, 0.82, 0.96),
        stripe_rgb: (0.75, 0.98, 1.00),
    },
    FishSpec {
        start_u: 0.33,
        base_y: 0.68,
        rx: 0.19,
        ry: 0.095,
        speed: 0.22,
        dir: 1.0,
        phase: 4.5,
        body_rgb: (0.76, 0.34, 0.92),
        stripe_rgb: (0.98, 0.72, 0.24),
    },
    FishSpec {
        start_u: 0.70,
        base_y: 0.44,
        rx: 0.16,
        ry: 0.085,
        speed: 0.35,
        dir: 1.0,
        phase: 5.4,
        body_rgb: (0.95, 0.36, 0.56),
        stripe_rgb: (0.98, 0.86, 0.62),
    },
];

/// Static specification for one steady ambient rising bubble column in Aquarium.
#[derive(Clone, Copy)]
struct BubbleSpec {
    /// Normalized horizontal base column in `[0.0, 1.0]`.
    base_u: f32,
    /// Vertical rise speed in bar heights per second.
    rise_speed: f32,
    /// Outer bubble radius in aspect-scaled units.
    radius: f32,
    /// Wobble and vertical cycle phase offset in radians.
    phase: f32,
}

/// Steady ambient rising bubble columns distributed across the Aquarium bar.
const AQUARIUM_BUBBLE_SPECS: [BubbleSpec; AQUARIUM_BUBBLE_COUNT] = [
    BubbleSpec {
        base_u: 0.11,
        rise_speed: 0.14,
        radius: 0.052,
        phase: 0.3,
    },
    BubbleSpec {
        base_u: 0.27,
        rise_speed: 0.11,
        radius: 0.044,
        phase: 1.5,
    },
    BubbleSpec {
        base_u: 0.45,
        rise_speed: 0.16,
        radius: 0.056,
        phase: 2.8,
    },
    BubbleSpec {
        base_u: 0.61,
        rise_speed: 0.12,
        radius: 0.046,
        phase: 4.1,
    },
    BubbleSpec {
        base_u: 0.77,
        rise_speed: 0.15,
        radius: 0.050,
        phase: 5.2,
    },
    BubbleSpec {
        base_u: 0.90,
        rise_speed: 0.13,
        radius: 0.042,
        phase: 0.9,
    },
];

/// Relative formation offset for one minnow inside the periodic Aquarium darting school.
#[derive(Clone, Copy)]
struct MinnowOffsetSpec {
    /// Horizontal offset behind the lead minnow in aspect-scaled units.
    dx: f32,
    /// Vertical offset relative to the school baseline in `[0.0, 1.0]`.
    dy: f32,
}

/// Staggered V-formation offsets for the periodic Aquarium minnow school.
const AQUARIUM_MINNOW_FORMATION: [MinnowOffsetSpec; AQUARIUM_MINNOW_COUNT] = [
    MinnowOffsetSpec { dx: 0.00, dy: 0.00 },
    MinnowOffsetSpec {
        dx: -0.22,
        dy: -0.07,
    },
    MinnowOffsetSpec {
        dx: -0.24,
        dy: 0.07,
    },
    MinnowOffsetSpec {
        dx: -0.46,
        dy: -0.12,
    },
    MinnowOffsetSpec {
        dx: -0.48,
        dy: 0.11,
    },
];

/// Static specification for one bubble emitted during an Aquarium seabed bubble burst.
#[derive(Clone, Copy)]
struct BurstBubbleSpec {
    /// Horizontal drift offset from the seabed vent in aspect-scaled units.
    spread: f32,
    /// Normalized release delay inside the burst window in `[0.0, 1.0)`.
    delay: f32,
    /// Outer bubble radius in aspect-scaled units.
    radius: f32,
    /// Relative rise-speed multiplier inside the burst window.
    speed_mul: f32,
}

/// Staggered bubbles emitted during each periodic Aquarium seabed vent burst.
const AQUARIUM_BURST_SPECS: [BurstBubbleSpec; AQUARIUM_BURST_BUBBLE_COUNT] = [
    BurstBubbleSpec {
        spread: -0.14,
        delay: 0.00,
        radius: 0.068,
        speed_mul: 1.00,
    },
    BurstBubbleSpec {
        spread: 0.04,
        delay: 0.08,
        radius: 0.078,
        speed_mul: 1.08,
    },
    BurstBubbleSpec {
        spread: -0.04,
        delay: 0.16,
        radius: 0.062,
        speed_mul: 0.94,
    },
    BurstBubbleSpec {
        spread: 0.15,
        delay: 0.22,
        radius: 0.072,
        speed_mul: 1.02,
    },
    BurstBubbleSpec {
        spread: 0.08,
        delay: 0.30,
        radius: 0.058,
        speed_mul: 0.90,
    },
];

impl AquariumFrame {
    /// Precomputes all Aquarium fish, kelp, bubbles, and periodic ambient events for `phase_ms`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * MS_TO_SECS;
        let span = aspect + 1.2;

        let mut kelp_x = [0.0f32; AQUARIUM_KELP_COUNT];
        for (slot, spec) in kelp_x.iter_mut().zip(AQUARIUM_KELP_SPECS.iter()) {
            *slot = spec.anchor_u * aspect;
        }

        let mut fish = [AquariumFish {
            cx: 0.0,
            cy: 0.5,
            rx: 0.18,
            ry: 0.09,
            dir: 1.0,
            tail_wag: 0.0,
            body_rgb: (0.9, 0.4, 0.2),
            stripe_rgb: (1.0, 1.0, 1.0),
        }; AQUARIUM_FISH_COUNT];

        for (slot, spec) in fish.iter_mut().zip(AQUARIUM_FISH_SPECS.iter()) {
            let raw_x = spec.start_u * span + secs * spec.speed * spec.dir;
            let cx = wrap_positive(raw_x, span) - 0.6;
            let cy = spec.base_y + 0.055 * fast_sin(secs * 1.15 + spec.phase);
            let tail_wag = 0.025 * fast_sin(secs * 7.5 + spec.phase);
            *slot = AquariumFish {
                cx,
                cy,
                rx: spec.rx,
                ry: spec.ry,
                dir: spec.dir,
                tail_wag,
                body_rgb: spec.body_rgb,
                stripe_rgb: spec.stripe_rgb,
            };
        }

        let mut bubbles = [AquariumBubble {
            cx: 0.0,
            cy: 0.5,
            radius: 0.05,
            alpha: 0.5,
        }; AQUARIUM_BUBBLE_COUNT];

        for (slot, spec) in bubbles.iter_mut().zip(AQUARIUM_BUBBLE_SPECS.iter()) {
            let progress = wrap_positive(secs * spec.rise_speed + spec.phase * 0.19, 1.0);
            let cy = 0.94 - progress * 0.92;
            let cx = spec.base_u * aspect + 0.06 * fast_sin(secs * 2.2 + spec.phase);
            let edge_fade =
                smoothstep(0.0, 0.12, progress) * (1.0 - smoothstep(0.84, 1.0, progress));
            *slot = AquariumBubble {
                cx,
                cy,
                radius: spec.radius,
                alpha: 0.55 * edge_fade,
            };
        }

        let school_cycle = phase_ms / AQUARIUM_SCHOOL_PERIOD_MS;
        let school_offset_ms = phase_ms % AQUARIUM_SCHOOL_PERIOD_MS;
        let school_active = school_offset_ms < AQUARIUM_SCHOOL_DURATION_MS;
        let mut minnows = [AquariumMinnow {
            cx: -2.0,
            cy: 0.5,
            dir: 1.0,
            alpha: 0.0,
        }; AQUARIUM_MINNOW_COUNT];

        if school_active {
            let progress = (school_offset_ms as f32) / (AQUARIUM_SCHOOL_DURATION_MS as f32);
            let dir = if school_cycle.is_multiple_of(2) {
                1.0
            } else {
                -1.0
            };
            let lead_x = if dir > 0.0 {
                -0.7 + progress * (aspect + 1.4)
            } else {
                (aspect + 0.7) - progress * (aspect + 1.4)
            };
            let base_y = 0.24 + ((school_cycle % 3) as f32) * 0.14;
            let envelope = fast_sin(progress * PI).clamp(0.0, 1.0);
            for (slot, offset) in minnows.iter_mut().zip(AQUARIUM_MINNOW_FORMATION.iter()) {
                let wobble = 0.03 * fast_sin(progress * 9.0 + offset.dx * 4.0);
                *slot = AquariumMinnow {
                    cx: lead_x + offset.dx * dir,
                    cy: (base_y + offset.dy + wobble).clamp(0.10, 0.80),
                    dir,
                    alpha: envelope,
                };
            }
        }

        let burst_cycle = phase_ms / AQUARIUM_BURST_PERIOD_MS;
        let burst_offset_ms = phase_ms % AQUARIUM_BURST_PERIOD_MS;
        let burst_active = (AQUARIUM_BURST_START_MS
            ..AQUARIUM_BURST_START_MS + AQUARIUM_BURST_DURATION_MS)
            .contains(&burst_offset_ms);
        let mut burst_bubbles = [AquariumBubble {
            cx: -2.0,
            cy: 1.2,
            radius: 0.05,
            alpha: 0.0,
        }; AQUARIUM_BURST_BUBBLE_COUNT];

        if burst_active {
            let local_ms = burst_offset_ms - AQUARIUM_BURST_START_MS;
            let progress = (local_ms as f32) / (AQUARIUM_BURST_DURATION_MS as f32);
            let tail_fade = 1.0 - smoothstep(0.88, 1.0, progress);
            let vent_x = AQUARIUM_BURST_VENT_ANCHORS
                [(burst_cycle as usize) % AQUARIUM_BURST_VENT_ANCHORS.len()]
                * aspect;
            for (slot, spec) in burst_bubbles.iter_mut().zip(AQUARIUM_BURST_SPECS.iter()) {
                let p =
                    ((progress - spec.delay) * spec.speed_mul / (1.0 - spec.delay)).clamp(0.0, 1.0);
                let fade = smoothstep(0.0, 0.15, p) * (1.0 - smoothstep(0.75, 1.0, p)) * tail_fade;
                let cx = vent_x
                    + spec.spread * (0.4 + p)
                    + 0.04 * fast_sin(p * 8.0 + spec.spread * 10.0);
                let cy = 0.94 - p * 0.88;
                *slot = AquariumBubble {
                    cx,
                    cy,
                    radius: spec.radius,
                    alpha: 0.92 * fade,
                };
            }
        }

        Self {
            secs,
            aspect,
            kelp_x,
            fish,
            bubbles,
            school_active,
            minnows,
            burst_active,
            burst_bubbles,
        }
    }
}

/// Aquarium: underwater caustic gradient, swaying kelp, swimming fish, rising bubbles, and periodic marine events.
fn render_aquarium_pixel(sx: f32, v: f32, frame: &AquariumFrame) -> (f32, f32, f32) {
    let depth = v.clamp(0.0, 1.0);
    let top_water = (0.04, 0.28, 0.42);
    let deep_water = (0.01, 0.07, 0.16);
    let mut rgb = lerp_rgb(top_water, deep_water, depth);

    let caustic_a = fast_sin(sx * 1.45 + frame.secs * 0.62 + depth * 2.4);
    let caustic_b = fast_sin(sx * 2.25 - frame.secs * 0.47 - depth * 1.8);
    let caustic_ridge = (0.5 + 0.5 * caustic_a * caustic_b).powi(3);
    let surface_fade = (1.0 - depth) * (1.0 - depth);
    rgb = add_rgb(rgb, (0.14, 0.42, 0.48), caustic_ridge * surface_fade * 0.85);

    let sand_line = 0.88 + 0.03 * fast_sin(sx * 1.2 + 0.7);
    if v > sand_line {
        let sand_blend = smoothstep(sand_line, sand_line + 0.06, v);
        let ripple = 0.5 + 0.5 * fast_sin(sx * 3.8 + v * 10.0);
        let sand_rgb = (0.16 + 0.05 * ripple, 0.18 + 0.04 * ripple, 0.14);
        rgb = lerp_rgb(rgb, sand_rgb, sand_blend);
    }

    let height_from_bed = 1.0 - v;
    for (spec, &anchor_x) in AQUARIUM_KELP_SPECS.iter().zip(frame.kelp_x.iter()) {
        if height_from_bed > 0.0 && height_from_bed <= spec.height {
            let norm_h = height_from_bed / spec.height;
            let sway =
                0.15 * norm_h * fast_sin(frame.secs * spec.sway_speed + spec.phase + norm_h * 4.2);
            let center_x = anchor_x + sway;
            let blade_w = spec.half_width * (1.0 - 0.55 * norm_h);
            let dist = (sx - center_x).abs();
            if dist < blade_w * 1.35 {
                let coverage = 1.0 - smoothstep(blade_w * 0.45, blade_w * 1.35, dist);
                let frond = (
                    0.05 * spec.tint,
                    (0.32 + 0.20 * norm_h) * spec.tint,
                    (0.20 + 0.08 * norm_h) * spec.tint,
                );
                rgb = lerp_rgb(rgb, frond, coverage * 0.85);
            }
        }
    }

    if frame.school_active {
        for minnow in &frame.minnows {
            let lx = (sx - minnow.cx) * minnow.dir;
            let ly = v - minnow.cy;
            let body_d = (lx / 0.105) * (lx / 0.105) + (ly / 0.048) * (ly / 0.048);
            if body_d < 1.35 {
                let mask = (1.0 - smoothstep(0.55, 1.35, body_d)) * minnow.alpha;
                let shimmer = if ly < 0.0 {
                    (0.68, 0.94, 1.00)
                } else {
                    (0.42, 0.78, 0.92)
                };
                rgb = lerp_rgb(rgb, shimmer, mask * 0.92);
            } else if (-0.175..-0.075).contains(&lx) {
                let tail_half = 0.015 + (-0.075 - lx) * 0.55;
                let td = ly.abs();
                if td < tail_half {
                    let tail_mask = (1.0 - td / tail_half) * minnow.alpha * 0.75;
                    rgb = lerp_rgb(rgb, (0.50, 0.86, 0.96), tail_mask);
                }
            }
        }
    }

    for fish in &frame.fish {
        let lx = (sx - fish.cx) * fish.dir;
        let ly = v - fish.cy;
        if lx.abs() > fish.rx * 2.2 || ly.abs() > fish.ry * 1.8 {
            continue;
        }

        let tail_start = -fish.rx * 0.72;
        let tail_end = -fish.rx * 1.55;
        if lx >= tail_end && lx <= tail_start {
            let tail_t = (tail_start - lx) / (tail_start - tail_end);
            let tail_half = fish.ry * (0.28 + 0.75 * tail_t);
            let tail_dy = (ly - fish.tail_wag * tail_t).abs();
            if tail_dy < tail_half {
                let tail_alpha = 1.0 - smoothstep(tail_half * 0.5, tail_half, tail_dy);
                let tail_rgb = lerp_rgb(fish.body_rgb, fish.stripe_rgb, 0.45);
                rgb = lerp_rgb(rgb, tail_rgb, tail_alpha * 0.85);
            }
        }

        let nx = lx / fish.rx;
        let ny = ly / fish.ry;
        let body_r2 = nx * nx + ny * ny;
        if body_r2 < 1.25 {
            let mask = 1.0 - smoothstep(0.65, 1.25, body_r2);
            let stripe = smoothstep(0.28, 0.0, (nx + 0.05).abs()) * 0.72;
            let shading = 0.78 + 0.26 * (1.0 - (ny + 0.4).clamp(0.0, 1.0));
            let base = lerp_rgb(fish.body_rgb, fish.stripe_rgb, stripe);
            let mut color = (base.0 * shading, base.1 * shading, base.2 * shading);

            let eye_dx = lx - fish.rx * 0.44;
            let eye_dy = ly + fish.ry * 0.16;
            let eye_d2 = eye_dx * eye_dx + eye_dy * eye_dy;
            let eye_r2 = (fish.ry * 0.28) * (fish.ry * 0.28);
            if eye_d2 < eye_r2 {
                color = (0.04, 0.06, 0.10);
            }
            rgb = lerp_rgb(rgb, color, mask);
        }
    }

    for bubble in &frame.bubbles {
        rgb = blend_aquarium_bubble(rgb, sx, v, bubble);
    }
    if frame.burst_active {
        for bubble in &frame.burst_bubbles {
            rgb = blend_aquarium_bubble(rgb, sx, v, bubble);
        }
    }

    rgb
}

/// Blends one translucent rising bubble ring and specular highlight onto `rgb`.
#[inline]
fn blend_aquarium_bubble(
    rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    bubble: &AquariumBubble,
) -> (f32, f32, f32) {
    if bubble.alpha <= 0.01 {
        return rgb;
    }
    let dx = sx - bubble.cx;
    let dy = v - bubble.cy;
    let d2 = dx * dx + dy * dy;
    let outer = bubble.radius * 1.35;
    if d2 >= outer * outer {
        return rgb;
    }
    let dist = d2.sqrt();
    let ring = 1.0
        - smoothstep(
            bubble.radius * 0.25,
            outer,
            (dist - bubble.radius * 0.72).abs(),
        );
    let fill = 1.0 - smoothstep(0.0, outer, dist);
    let highlight = if dx < 0.0 && dy < 0.0 { 0.42 } else { 0.0 };
    let weight = (0.35 * fill + 0.65 * ring + highlight * fill) * bubble.alpha;
    add_rgb(rgb, (0.64, 0.92, 1.00), weight)
}

/// Static specification for one star in the Space multi-layer parallax starfield.
#[derive(Clone, Copy)]
struct StarSpec {
    /// Initial normalized horizontal coordinate in `[0.0, 1.0]`.
    u: f32,
    /// Vertical coordinate in `[0.0, 1.0]`.
    v: f32,
    /// Parallax horizontal drift speed in aspect-scaled units per second.
    drift_speed: f32,
    /// Twinkle angular velocity in radians per second.
    twinkle_speed: f32,
    /// Twinkle phase offset in radians.
    phase: f32,
    /// Visual radius in aspect-scaled units.
    radius: f32,
    /// Star RGB tint.
    rgb: (f32, f32, f32),
}

/// Precomputed per-frame state for one twinkling star in Space.
#[derive(Clone, Copy)]
struct SpaceStar {
    /// Horizontal center in aspect-scaled bar space.
    cx: f32,
    /// Vertical center in `[0.0, 1.0]`.
    cy: f32,
    /// Visual radius in aspect-scaled units.
    radius: f32,
    /// Twinkled brightness scalar for this frame.
    brightness: f32,
    /// Star RGB tint.
    rgb: (f32, f32, f32),
}

/// Precomputed per-frame state for the periodic Space shooting-star / comet event.
#[derive(Clone, Copy)]
struct SpaceComet {
    /// Whether the comet streak is visible on this frame.
    active: bool,
    /// Comet head horizontal coordinate in aspect-scaled bar space.
    head_x: f32,
    /// Comet head vertical coordinate in `[0.0, 1.0]`.
    head_y: f32,
    /// Normalized travel direction X component.
    dir_x: f32,
    /// Normalized travel direction Y component.
    dir_y: f32,
    /// Tail length in aspect-scaled units.
    tail_len: f32,
    /// Smooth fade envelope in `[0.0, 1.0]`.
    intensity: f32,
    /// Comet tail RGB tint.
    tint: (f32, f32, f32),
}

/// Precomputed stack-only scene snapshot for one Space frame.
#[derive(Clone, Copy)]
struct SpaceFrame {
    /// Wrapped animation clock in seconds.
    secs: f32,
    /// Frame width-to-height aspect ratio (`width / height`).
    aspect: f32,
    /// Twinkling parallax starfield entries for this frame.
    stars: [SpaceStar; SPACE_STAR_COUNT],
    /// Drifting ringed gas-giant center X in aspect-scaled space.
    planet_x: f32,
    /// Drifting ringed gas-giant center Y in `[0.0, 1.0]`.
    planet_y: f32,
    /// Drifting crescent moon center X in aspect-scaled space.
    moon_x: f32,
    /// Drifting crescent moon center Y in `[0.0, 1.0]`.
    moon_y: f32,
    /// Periodic shooting star / comet state for this frame.
    comet: SpaceComet,
}

/// Multi-layer parallax starfield table distributed across the wide Space bar.
const SPACE_STAR_SPECS: [StarSpec; SPACE_STAR_COUNT] = [
    StarSpec {
        u: 0.03,
        v: 0.22,
        drift_speed: 0.014,
        twinkle_speed: 1.7,
        phase: 0.2,
        radius: 0.055,
        rgb: (0.80, 0.88, 1.00),
    },
    StarSpec {
        u: 0.08,
        v: 0.74,
        drift_speed: 0.028,
        twinkle_speed: 2.3,
        phase: 1.1,
        radius: 0.072,
        rgb: (1.00, 0.94, 0.82),
    },
    StarSpec {
        u: 0.13,
        v: 0.40,
        drift_speed: 0.010,
        twinkle_speed: 1.4,
        phase: 2.3,
        radius: 0.048,
        rgb: (0.72, 0.82, 1.00),
    },
    StarSpec {
        u: 0.18,
        v: 0.16,
        drift_speed: 0.038,
        twinkle_speed: 2.8,
        phase: 0.7,
        radius: 0.084,
        rgb: (0.94, 0.97, 1.00),
    },
    StarSpec {
        u: 0.23,
        v: 0.82,
        drift_speed: 0.016,
        twinkle_speed: 1.9,
        phase: 3.5,
        radius: 0.052,
        rgb: (0.86, 0.82, 1.00),
    },
    StarSpec {
        u: 0.27,
        v: 0.52,
        drift_speed: 0.025,
        twinkle_speed: 2.1,
        phase: 4.8,
        radius: 0.068,
        rgb: (1.00, 0.92, 0.78),
    },
    StarSpec {
        u: 0.32,
        v: 0.24,
        drift_speed: 0.012,
        twinkle_speed: 1.5,
        phase: 5.4,
        radius: 0.050,
        rgb: (0.76, 0.90, 1.00),
    },
    StarSpec {
        u: 0.38,
        v: 0.70,
        drift_speed: 0.034,
        twinkle_speed: 2.6,
        phase: 1.8,
        radius: 0.080,
        rgb: (0.96, 0.96, 1.00),
    },
    StarSpec {
        u: 0.43,
        v: 0.32,
        drift_speed: 0.018,
        twinkle_speed: 1.8,
        phase: 2.9,
        radius: 0.058,
        rgb: (0.84, 0.92, 1.00),
    },
    StarSpec {
        u: 0.48,
        v: 0.86,
        drift_speed: 0.011,
        twinkle_speed: 1.3,
        phase: 0.4,
        radius: 0.046,
        rgb: (0.74, 0.80, 0.98),
    },
    StarSpec {
        u: 0.53,
        v: 0.18,
        drift_speed: 0.030,
        twinkle_speed: 2.4,
        phase: 4.1,
        radius: 0.074,
        rgb: (1.00, 0.90, 0.76),
    },
    StarSpec {
        u: 0.58,
        v: 0.60,
        drift_speed: 0.015,
        twinkle_speed: 1.6,
        phase: 5.9,
        radius: 0.054,
        rgb: (0.82, 0.90, 1.00),
    },
    StarSpec {
        u: 0.63,
        v: 0.30,
        drift_speed: 0.040,
        twinkle_speed: 3.0,
        phase: 2.0,
        radius: 0.086,
        rgb: (0.92, 0.98, 1.00),
    },
    StarSpec {
        u: 0.68,
        v: 0.78,
        drift_speed: 0.022,
        twinkle_speed: 2.0,
        phase: 3.1,
        radius: 0.064,
        rgb: (0.98, 0.88, 0.94),
    },
    StarSpec {
        u: 0.73,
        v: 0.44,
        drift_speed: 0.012,
        twinkle_speed: 1.4,
        phase: 4.5,
        radius: 0.048,
        rgb: (0.76, 0.86, 1.00),
    },
    StarSpec {
        u: 0.78,
        v: 0.16,
        drift_speed: 0.027,
        twinkle_speed: 2.2,
        phase: 1.4,
        radius: 0.070,
        rgb: (1.00, 0.96, 0.84),
    },
    StarSpec {
        u: 0.83,
        v: 0.68,
        drift_speed: 0.036,
        twinkle_speed: 2.7,
        phase: 0.9,
        radius: 0.082,
        rgb: (0.90, 0.96, 1.00),
    },
    StarSpec {
        u: 0.87,
        v: 0.34,
        drift_speed: 0.016,
        twinkle_speed: 1.7,
        phase: 3.7,
        radius: 0.056,
        rgb: (0.84, 0.88, 1.00),
    },
    StarSpec {
        u: 0.91,
        v: 0.82,
        drift_speed: 0.024,
        twinkle_speed: 2.1,
        phase: 5.0,
        radius: 0.066,
        rgb: (1.00, 0.90, 0.80),
    },
    StarSpec {
        u: 0.95,
        v: 0.22,
        drift_speed: 0.013,
        twinkle_speed: 1.5,
        phase: 2.6,
        radius: 0.050,
        rgb: (0.78, 0.88, 1.00),
    },
    StarSpec {
        u: 0.11,
        v: 0.56,
        drift_speed: 0.020,
        twinkle_speed: 1.9,
        phase: 4.3,
        radius: 0.060,
        rgb: (0.88, 0.94, 1.00),
    },
    StarSpec {
        u: 0.61,
        v: 0.88,
        drift_speed: 0.029,
        twinkle_speed: 2.5,
        phase: 1.6,
        radius: 0.072,
        rgb: (0.94, 0.92, 1.00),
    },
];

impl SpaceFrame {
    /// Precomputes all Space starfield layers, drifting celestial bodies, and periodic comet state for `phase_ms`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * MS_TO_SECS;

        let mut stars = [SpaceStar {
            cx: 0.0,
            cy: 0.0,
            radius: 0.05,
            brightness: 0.5,
            rgb: (1.0, 1.0, 1.0),
        }; SPACE_STAR_COUNT];

        let star_span = aspect + SPACE_STAR_WRAP_MARGIN * 2.0;
        for (slot, spec) in stars.iter_mut().zip(SPACE_STAR_SPECS.iter()) {
            let cx = wrap_positive(spec.u * star_span - secs * spec.drift_speed, star_span)
                - SPACE_STAR_WRAP_MARGIN;
            let brightness = 0.50 + 0.50 * fast_sin(secs * spec.twinkle_speed + spec.phase);
            *slot = SpaceStar {
                cx,
                cy: spec.v,
                radius: spec.radius,
                brightness,
                rgb: spec.rgb,
            };
        }

        let planet_x = aspect * (0.30 + 0.05 * fast_sin(secs * 0.08));
        let planet_y = 0.52 + 0.07 * fast_cos(secs * 0.06);
        let moon_x = aspect * (0.77 + 0.04 * fast_cos(secs * 0.07 + 1.2));
        let moon_y = 0.38 + 0.06 * fast_sin(secs * 0.09 + 0.5);

        let comet_cycle = phase_ms / SPACE_COMET_PERIOD_MS;
        let comet_offset_ms = phase_ms % SPACE_COMET_PERIOD_MS;
        let comet_active = (SPACE_COMET_START_MS..SPACE_COMET_START_MS + SPACE_COMET_DURATION_MS)
            .contains(&comet_offset_ms);

        let comet = if comet_active {
            let local_ms = comet_offset_ms - SPACE_COMET_START_MS;
            let progress = (local_ms as f32) / (SPACE_COMET_DURATION_MS as f32);
            let start_x = SPACE_COMET_START_ANCHORS
                [(comet_cycle as usize) % SPACE_COMET_START_ANCHORS.len()]
                * aspect;
            let travel_x = aspect * 0.42;
            let start_y = if comet_cycle.is_multiple_of(2) {
                0.14
            } else {
                0.22
            };
            let travel_y = 0.56;
            let len = (travel_x * travel_x + travel_y * travel_y).sqrt();
            let dir_x = travel_x / len;
            let dir_y = travel_y / len;
            let head_x = start_x + travel_x * progress;
            let head_y = start_y + travel_y * progress;
            let intensity = fast_sin(progress * PI).clamp(0.0, 1.0);
            let tint = if comet_cycle.is_multiple_of(2) {
                (0.70, 0.92, 1.00)
            } else {
                (1.00, 0.86, 0.62)
            };
            SpaceComet {
                active: true,
                head_x,
                head_y,
                dir_x,
                dir_y,
                tail_len: 1.05,
                intensity,
                tint,
            }
        } else {
            SpaceComet {
                active: false,
                head_x: -2.0,
                head_y: -2.0,
                dir_x: 1.0,
                dir_y: 0.0,
                tail_len: 1.0,
                intensity: 0.0,
                tint: (0.70, 0.92, 1.00),
            }
        };

        Self {
            secs,
            aspect,
            stars,
            planet_x,
            planet_y,
            moon_x,
            moon_y,
            comet,
        }
    }
}

/// Space: cosmic nebula drift, multi-layer twinkling starfield, ringed planet and moon, and periodic comet streaks.
fn render_space_pixel(sx: f32, v: f32, frame: &SpaceFrame) -> (f32, f32, f32) {
    let mut rgb = (0.018, 0.022, 0.058);

    let warp = 0.55 * fast_sin(sx * 0.45 + frame.secs * 0.14 + v * 1.9);
    let neb_a = 0.5
        + 0.5
            * fast_sin(sx * 0.62 - frame.secs * 0.11 + warp)
            * fast_cos(v * 3.1 + frame.secs * 0.09);
    let neb_b = 0.5
        + 0.5
            * fast_cos(sx * 0.48 + frame.secs * 0.08 - v * 2.2)
            * fast_sin(sx * 0.85 - frame.secs * 0.13 + 1.3);
    let cloud_a = neb_a * neb_a;
    let cloud_b = neb_b * neb_b;
    rgb = add_rgb(rgb, (0.26, 0.08, 0.36), cloud_a * 0.62);
    rgb = add_rgb(rgb, (0.05, 0.22, 0.42), cloud_b * 0.64);
    rgb = add_rgb(rgb, (0.22, 0.10, 0.20), cloud_a * cloud_b * 0.45);

    for star in &frame.stars {
        let dx = sx - star.cx;
        let dy = v - star.cy;
        let cutoff = star.radius * 2.4;
        let d2 = dx * dx + dy * dy;
        if d2 < cutoff * cutoff {
            let norm_d2 = d2 / (star.radius * star.radius);
            let glow = 1.0 / (1.0 + 3.8 * norm_d2);
            let core = 1.0 - smoothstep(0.0, 0.75, norm_d2);
            let weight = (0.48 * glow + 0.65 * core) * star.brightness;
            rgb = add_rgb(rgb, star.rgb, weight);
        }
    }

    let mdx = sx - frame.moon_x;
    let mdy = v - frame.moon_y;
    let md2 = mdx * mdx + mdy * mdy;
    let moon_r = 0.145;
    if md2 < (moon_r * 1.35) * (moon_r * 1.35) {
        let dist = md2.sqrt();
        let mask = 1.0 - smoothstep(moon_r * 0.80, moon_r * 1.15, dist);
        let nx = mdx / moon_r;
        let ny = mdy / moon_r;
        let lit = smoothstep(-0.25, 0.75, -nx * 0.78 - ny * 0.48);
        let crater = 0.92 + 0.08 * fast_sin(nx * 5.0 + ny * 4.0);
        let moon_rgb = (
            (0.14 + 0.68 * lit) * crater,
            (0.16 + 0.72 * lit) * crater,
            (0.24 + 0.70 * lit) * crater,
        );
        rgb = lerp_rgb(rgb, moon_rgb, mask);
    }

    let pdx = sx - frame.planet_x;
    let pdy = v - frame.planet_y;
    if pdx.abs() < 0.65 && pdy.abs() < 0.40 {
        let planet_r = 0.255;
        let tilt_x = pdx * 0.94 + pdy * 0.34;
        let tilt_y = -pdx * 0.34 + pdy * 0.94;
        let ring_norm =
            ((tilt_x / 0.56) * (tilt_x / 0.56) + (tilt_y / 0.145) * (tilt_y / 0.145)).sqrt();
        let in_ring = ring_norm > 0.62 && ring_norm < 1.05;
        let ring = if in_ring {
            let ring_alpha =
                smoothstep(0.62, 0.72, ring_norm) * (1.0 - smoothstep(0.92, 1.05, ring_norm));
            let ring_band = 0.80 + 0.20 * fast_sin(ring_norm * 24.0);
            Some((
                ring_alpha,
                (0.86 * ring_band, 0.78 * ring_band, 0.64 * ring_band),
            ))
        } else {
            None
        };

        if let Some((ring_alpha, ring_rgb)) = ring
            && tilt_y < 0.0
        {
            rgb = lerp_rgb(rgb, ring_rgb, ring_alpha * 0.72);
        }

        let pd2 = pdx * pdx + pdy * pdy;
        if pd2 < (planet_r * 1.2) * (planet_r * 1.2) {
            let dist = pd2.sqrt();
            let mask = 1.0 - smoothstep(planet_r * 0.84, planet_r * 1.12, dist);
            let nx = pdx / planet_r;
            let ny = pdy / planet_r;
            let bands = 0.5 + 0.5 * fast_sin(tilt_y * 22.0 + 0.6 * fast_sin(tilt_x * 6.0));
            let lit = smoothstep(-0.55, 0.85, -nx * 0.76 - ny * 0.42);
            let base_planet = lerp_rgb((0.68, 0.38, 0.24), (0.94, 0.76, 0.52), bands);
            let shade = 0.22 + 0.88 * lit;
            let shaded = (
                base_planet.0 * shade,
                base_planet.1 * shade,
                base_planet.2 * shade,
            );
            rgb = lerp_rgb(rgb, shaded, mask);
        }

        if let Some((ring_alpha, ring_rgb)) = ring
            && tilt_y >= 0.0
        {
            rgb = lerp_rgb(rgb, ring_rgb, ring_alpha * 0.88);
        }
    }

    if frame.comet.active && frame.comet.intensity > 0.01 {
        let rel_x = sx - frame.comet.head_x;
        let rel_y = v - frame.comet.head_y;
        let along = -(rel_x * frame.comet.dir_x + rel_y * frame.comet.dir_y);
        let perp = (-rel_x * frame.comet.dir_y + rel_y * frame.comet.dir_x).abs();

        let head_d2 = rel_x * rel_x + rel_y * rel_y;
        if head_d2 < 0.14 * 0.14 {
            let head_glow = 1.0 / (1.0 + 260.0 * head_d2);
            rgb = add_rgb(
                rgb,
                (1.00, 0.99, 0.96),
                head_glow * 1.35 * frame.comet.intensity,
            );
        }
        if along >= 0.0 && along <= frame.comet.tail_len {
            let tail_t = 1.0 - along / frame.comet.tail_len;
            let width_at_t = 0.018 + 0.055 * tail_t;
            if perp < width_at_t * 2.2 {
                let radial = 1.0 - smoothstep(0.0, width_at_t * 2.2, perp);
                let tail_weight = radial * tail_t * tail_t * 0.95 * frame.comet.intensity;
                rgb = add_rgb(rgb, frame.comet.tint, tail_weight);
            }
        }
    }

    rgb
}
