use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::assets::{
    AmbientEventKind, AmbientGradientStop, AmbientLayerKind, AmbientParticleMotion,
    CustomAmbientSpec, validate_custom_ambient_id,
};
use crate::json::{JsonValue, parse_json};
use crate::session_persistence::{
    legacy_app_support_fallback_path, read_regular_text_file_if_exists, write_text_file_atomic,
};
use crate::theme::ThemeColors;

/// Relative path under `$HOME` for the persisted ambient sliver state file on macOS.
pub const DEFAULT_AMBIENT_STATE_RELATIVE_PATH: &str =
    "Library/Application Support/owo/mux/ambient.json";
/// Legacy 1-release fallback relative path under `$HOME` for `ambient.json`.
pub const LEGACY_AMBIENT_STATE_RELATIVE_PATH: &str =
    "Library/Application Support/owo-mux/ambient.json";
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

/// High-level visual taxonomy grouping built-in ambient presets in pickers and menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmbientCategory {
    /// High-DPI native GPUI vector ambient scenes harmonized with the active theme.
    Vector,
}

impl AmbientCategory {
    /// Canonical ordered list of all built-in ambient categories.
    pub const ALL: [Self; 1] = [Self::Vector];

    /// Stable snake_case identifier for persisted config and UI routing.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Vector => "vector",
        }
    }

    /// Parses a snake_case category slug into an `AmbientCategory`.
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim() {
            "vector" => Some(Self::Vector),
            _ => None,
        }
    }

    /// Human-readable display label shown in category headers and pickers.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Vector => "Vector",
        }
    }
}

/// Backward-compatible alias for the canonical 6 high-DPI native GPUI vector presets.
pub type VectorAmbientPreset = AmbientPreset;

/// Canonical 6 high-DPI native GPUI vector ambient presets rendered in the 56 px Row 1 Col 2 Ambient Top Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AmbientPreset {
    /// Multi-layer smooth bezier sine ribbons with translucent vertical gradient fills.
    #[default]
    HarmonicRibbons,
    /// Drifting machined elevation contour curves spanning the full bar width.
    TopographicIsolines,
    /// Geometric agent telemetry nodes and distance-attenuated connecting hairlines.
    ConstellationTelemetry,
    /// Clean precision vector activity/voice oscilloscope trace over a subtle graticule.
    PrecisionOscilloscope,
    /// Vanishing-point perspective floor grid beneath a warm accent horizon line.
    ArchitecturalHorizon,
    /// Machined concentric horological elliptical arcs with sweeping orbital markers.
    WatchmakerOrbitalArcs,
}

impl AmbientPreset {
    /// Canonical ordered list of all 6 built-in vector ambient presets.
    pub const ALL: [Self; 6] = [
        Self::HarmonicRibbons,
        Self::TopographicIsolines,
        Self::ConstellationTelemetry,
        Self::PrecisionOscilloscope,
        Self::ArchitecturalHorizon,
        Self::WatchmakerOrbitalArcs,
    ];

    /// Stable numeric preset identifier (`0..=5`).
    pub const fn id(self) -> u32 {
        match self {
            Self::HarmonicRibbons => 0,
            Self::TopographicIsolines => 1,
            Self::ConstellationTelemetry => 2,
            Self::PrecisionOscilloscope => 3,
            Self::ArchitecturalHorizon => 4,
            Self::WatchmakerOrbitalArcs => 5,
        }
    }

    /// Resolves a numeric preset identifier (`0..=5`) back to an `AmbientPreset`.
    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::HarmonicRibbons),
            1 => Some(Self::TopographicIsolines),
            2 => Some(Self::ConstellationTelemetry),
            3 => Some(Self::PrecisionOscilloscope),
            4 => Some(Self::ArchitecturalHorizon),
            5 => Some(Self::WatchmakerOrbitalArcs),
            _ => None,
        }
    }

    /// Maps an index modulo 6 into its canonical `AmbientPreset`.
    pub const fn from_index(index: u32) -> Self {
        match index % 6 {
            0 => Self::HarmonicRibbons,
            1 => Self::TopographicIsolines,
            2 => Self::ConstellationTelemetry,
            3 => Self::PrecisionOscilloscope,
            4 => Self::ArchitecturalHorizon,
            _ => Self::WatchmakerOrbitalArcs,
        }
    }

    /// Stable snake_case identifier persisted in `ambient.json`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::HarmonicRibbons => "harmonic_ribbons",
            Self::TopographicIsolines => "topographic_isolines",
            Self::ConstellationTelemetry => "constellation_telemetry",
            Self::PrecisionOscilloscope => "precision_oscilloscope",
            Self::ArchitecturalHorizon => "architectural_horizon",
            Self::WatchmakerOrbitalArcs => "watchmaker_orbital_arcs",
        }
    }

    /// Parses a persisted snake_case slug (including all 21 legacy slugs mapped via `id % 6`) into a canonical `AmbientPreset`.
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim() {
            "harmonic_ribbons"
            | "aurora_drift"
            | "assembly_line"
            | "neon_skyline"
            | "reaction_diffusion" => Some(Self::HarmonicRibbons),
            "topographic_isolines"
            | "liquid_plasma"
            | "corridor_crawl"
            | "campfire_night"
            | "ant_colony" => Some(Self::TopographicIsolines),
            "constellation_telemetry"
            | "breathing_moire"
            | "torchlit_dungeon"
            | "game_of_life"
            | "gravity_orbits" => Some(Self::ConstellationTelemetry),
            "precision_oscilloscope" | "lava_flow" | "rain_on_glass" | "boids_flock" => {
                Some(Self::PrecisionOscilloscope)
            }
            "architectural_horizon" | "aquarium" | "koi_pond" | "sandpile" => {
                Some(Self::ArchitecturalHorizon)
            }
            "watchmaker_orbital_arcs" | "space" | "solar_eclipse" | "wave_tank" => {
                Some(Self::WatchmakerOrbitalArcs)
            }
            _ => None,
        }
    }

    /// Human-readable display name shown in the Ambient picker, status bar, debug HUD, and Settings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::HarmonicRibbons => "Harmonic Ribbons",
            Self::TopographicIsolines => "Topographic Isolines",
            Self::ConstellationTelemetry => "Constellation Telemetry",
            Self::PrecisionOscilloscope => "Precision Oscilloscope",
            Self::ArchitecturalHorizon => "Architectural Horizon",
            Self::WatchmakerOrbitalArcs => "Watchmaker Orbital Arcs",
        }
    }

    /// Concise scene description shown in the `owo-mux://ambient` picker and metadata surfaces.
    pub const fn description(self) -> &'static str {
        match self {
            Self::HarmonicRibbons => {
                "Multi-layer bezier sine ribbons with translucent vertical gradient fills"
            }
            Self::TopographicIsolines => {
                "Drifting machined elevation contour curves spanning the full bar width"
            }
            Self::ConstellationTelemetry => {
                "Geometric agent telemetry nodes linked by distance-attenuated hairlines"
            }
            Self::PrecisionOscilloscope => {
                "Precision vector activity and voice trace over a subtle graticule"
            }
            Self::ArchitecturalHorizon => {
                "Vanishing-point perspective floor grid beneath an accent horizon line"
            }
            Self::WatchmakerOrbitalArcs => {
                "Machined concentric horological elliptical arcs with sweeping markers"
            }
        }
    }

    /// Classifies this preset into its `AmbientCategory` (`Vector`).
    pub const fn category(self) -> AmbientCategory {
        AmbientCategory::Vector
    }

    /// Returns the next preset in canonical order, wrapping from `WatchmakerOrbitalArcs` to `HarmonicRibbons`.
    pub const fn next(self) -> Self {
        match self {
            Self::HarmonicRibbons => Self::TopographicIsolines,
            Self::TopographicIsolines => Self::ConstellationTelemetry,
            Self::ConstellationTelemetry => Self::PrecisionOscilloscope,
            Self::PrecisionOscilloscope => Self::ArchitecturalHorizon,
            Self::ArchitecturalHorizon => Self::WatchmakerOrbitalArcs,
            Self::WatchmakerOrbitalArcs => Self::HarmonicRibbons,
        }
    }

    /// Returns the previous preset in canonical order, wrapping from `HarmonicRibbons` to `WatchmakerOrbitalArcs`.
    pub const fn prev(self) -> Self {
        match self {
            Self::HarmonicRibbons => Self::WatchmakerOrbitalArcs,
            Self::TopographicIsolines => Self::HarmonicRibbons,
            Self::ConstellationTelemetry => Self::TopographicIsolines,
            Self::PrecisionOscilloscope => Self::ConstellationTelemetry,
            Self::ArchitecturalHorizon => Self::PrecisionOscilloscope,
            Self::WatchmakerOrbitalArcs => Self::ArchitecturalHorizon,
        }
    }

    /// Returns the canonical high-DPI `VectorAmbientPreset` style for this preset.
    pub const fn vector_preset(self) -> VectorAmbientPreset {
        self
    }

    /// Renders a theme-harmonized 6-state Vector Ambient BGRA8 frame driven solely by `colors` semantic slots.
    pub fn render_themed_frame_bgra(
        self,
        colors: &ThemeColors,
        state: &str,
        width: usize,
        height: usize,
        phase_ms: u64,
        out_bgra: &mut [u8],
    ) -> Option<usize> {
        if width == 0 || height == 0 || width > MAX_AMBIENT_WIDTH || height > MAX_AMBIENT_HEIGHT {
            return None;
        }
        let byte_count = width.checked_mul(height)?.checked_mul(BYTES_PER_PIXEL)?;
        if out_bgra.len() < byte_count {
            return None;
        }
        let use_neon = cfg!(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ));
        let mut row = RgbRow::zeroed();
        let height_f32 = height as f32;
        for y in 0..height {
            let v = (y as f32 + 0.5) / height_f32;
            synthesize_themed_vector_row(self.id() % 6, colors, state, v, width, phase_ms, &mut row);
            let row_start = y * width * BYTES_PER_PIXEL;
            let row_out = &mut out_bgra[row_start..row_start + width * BYTES_PER_PIXEL];
            pack_rgb_row_u8(&row, width, row_out, true, use_neon);
        }
        Some(byte_count)
    }

    /// Renders a theme-harmonized 6-state Vector Ambient full-range NV12 (`420f`) frame into strided Y/CbCr planes.
    #[allow(clippy::too_many_arguments)]
    pub fn render_themed_nv12_planes(
        self,
        colors: &ThemeColors,
        state: &str,
        width: usize,
        height: usize,
        phase_ms: u64,
        y_plane: &mut [u8],
        y_stride: usize,
        cbcr_plane: &mut [u8],
        cbcr_stride: usize,
    ) -> Option<()> {
        if width == 0
            || height == 0
            || width > MAX_AMBIENT_WIDTH
            || height > MAX_AMBIENT_HEIGHT
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return None;
        }
        if y_stride < width || cbcr_stride < width {
            return None;
        }
        let chroma_height = height / 2;
        let required_y_bytes = y_stride.checked_mul(height)?;
        let required_cbcr_bytes = cbcr_stride.checked_mul(chroma_height)?;
        if y_plane.len() < required_y_bytes || cbcr_plane.len() < required_cbcr_bytes {
            return None;
        }
        let use_neon = cfg!(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ));
        let mut row0 = RgbRow::zeroed();
        let mut row1 = RgbRow::zeroed();
        let height_f32 = height as f32;
        let style_id = self.id() % 6;
        for cy in 0..chroma_height {
            let y0 = cy * 2;
            let y1 = y0 + 1;
            let v0 = (y0 as f32 + 0.5) / height_f32;
            let v1 = (y1 as f32 + 0.5) / height_f32;
            synthesize_themed_vector_row(style_id, colors, state, v0, width, phase_ms, &mut row0);
            synthesize_themed_vector_row(style_id, colors, state, v1, width, phase_ms, &mut row1);

            let y0_start = y0 * y_stride;
            let y1_start = y1 * y_stride;
            let (head_y, tail_y) = y_plane.split_at_mut(y1_start);
            let y0_row = &mut head_y[y0_start..y0_start + width];
            let y1_row = &mut tail_y[..width];
            let cbcr_row = &mut cbcr_plane[cy * cbcr_stride..cy * cbcr_stride + width];
            pack_nv12_row_pair(&row0, &row1, width, y0_row, y1_row, cbcr_row, use_neon);
        }
        Some(())
    }
}

impl std::str::FromStr for AmbientPreset {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_slug(s).ok_or_else(|| format!("unknown ambient preset `{s}`"))
    }
}

/// Converts an `[r, g, b]` byte triplet into normalized `[0.0, 1.0]` floats.
#[inline]
fn rgb_bytes_to_f32(rgb: [u8; 3]) -> (f32, f32, f32) {
    (
        f32::from(rgb[0]) / MAX_CHANNEL_F32,
        f32::from(rgb[1]) / MAX_CHANNEL_F32,
        f32::from(rgb[2]) / MAX_CHANNEL_F32,
    )
}

/// Synthesizes one row of a theme-harmonized 6-state Vector Ambient Top Bar into `row` with zero heap allocations.
fn synthesize_themed_vector_row(
    style_id: u32,
    colors: &ThemeColors,
    state: &str,
    v: f32,
    width: usize,
    phase_ms: u64,
    row: &mut RgbRow,
) {
    let (bg_u8, state_u8, accent_u8) = AmbientSliverState::state_palette_rgb(state, colors);
    let bg = rgb_bytes_to_f32(bg_u8);
    let panel = rgb_bytes_to_f32(unpack_rgb(colors.bg_panel));
    let state_col = rgb_bytes_to_f32(state_u8);
    let accent_col = rgb_bytes_to_f32(accent_u8);
    let (speed, amp, intensity) = match state.as_bytes() {
        b"thinking" => (1.20_f32, 0.22_f32, 0.72_f32),
        b"working" => (1.45_f32, 0.26_f32, 0.80_f32),
        b"happy" => (1.05_f32, 0.24_f32, 0.78_f32),
        b"alert" => (1.75_f32, 0.28_f32, 0.88_f32),
        b"sleeping" => (0.30_f32, 0.10_f32, 0.35_f32),
        _ => (0.65_f32, 0.18_f32, 0.55_f32),
    };
    let t = ((phase_ms % PHASE_WRAP_MS) as f32) * AMBIENT_PHASE_SPEED * speed;
    let base_grad = lerp_rgb(bg, panel, smoothstep(0.0, 1.0, v) * 0.45);
    let inv_w = 1.0 / (width as f32);

    for x in 0..width {
        let u = (x as f32 + 0.5) * inv_w;
        let ax = u * WIDE_BAR_ASPECT;
        let (primary_w, accent_w) = match style_id {
            1 => {
                let field = fast_sin(ax * 2.1 + t * 0.65) * 0.55
                    + fast_cos((v - 0.5) * 6.5 - t * 0.45) * 0.45;
                let contour = 1.0 - (fast_sin(field * 6.0).abs()).clamp(0.0, 1.0);
                let secondary = 1.0 - (fast_cos(field * 4.5 + u * 2.0).abs()).clamp(0.0, 1.0);
                (contour * contour * 0.68, secondary * secondary * 0.36)
            }
            2 => {
                let horizon = 0.52 + amp * 0.55 * fast_sin(u * 5.2 + t * 0.60);
                let band = 1.0 / (1.0 + 36.0 * (v - horizon) * (v - horizon));
                let node_wave = (0.5 + 0.5 * fast_sin(ax * 3.8 - t * 0.85)).powi(4);
                (band * 0.70, band * node_wave * 0.65)
            }
            3 => {
                let env = 0.08 + amp * (0.5 + 0.5 * fast_sin(u * 8.5 + t * 1.15));
                let center_d = (v - 0.5).abs();
                let core = 1.0 / (1.0 + 48.0 * (center_d - env * 0.55).powi(2));
                let fill = smoothstep(env, 0.0, center_d) * 0.35;
                (fill + core * 0.55, core * 0.45)
            }
            4 => {
                let h_d = (v - 0.58).abs();
                let horizon_glow = 1.0 / (1.0 + 40.0 * h_d * h_d);
                let grid = (0.5 + 0.5 * fast_cos(ax * 5.0 + t * 0.50)).powi(3);
                (horizon_glow * 0.62, horizon_glow * grid * 0.42)
            }
            5 => {
                let dx = ax - 2.25;
                let dy = (v - 0.5) * 2.2;
                let dist = (dx * dx + dy * dy).sqrt();
                let arc1 = (0.5 + 0.5 * fast_sin(dist * 7.5 - t * 0.90)).powi(3);
                let arc2 = (0.5 + 0.5 * fast_cos(dist * 5.0 + t * 0.65)).powi(4);
                (arc1 * 0.60, arc2 * 0.38)
            }
            _ => {
                let w1 = 0.48
                    + amp * fast_sin(u * 4.6 + t * 0.75)
                    + amp * 0.45 * fast_sin(u * 8.8 - t * 0.48);
                let w2 = 0.54
                    + amp * 0.85 * fast_cos(u * 3.5 - t * 0.55 + 1.7)
                    + amp * 0.35 * fast_sin(u * 7.0 + t * 0.36);
                let d1 = v - w1;
                let d2 = v - w2;
                let g1 = 1.0 / (1.0 + 30.0 * d1 * d1);
                let g2 = 1.0 / (1.0 + 26.0 * d2 * d2);
                (g1 * 0.72, g2 * 0.46)
            }
        };
        let with_state = lerp_rgb(base_grad, state_col, (primary_w * intensity).clamp(0.0, 0.88));
        let final_rgb = lerp_rgb(with_state, accent_col, (accent_w * intensity).clamp(0.0, 0.65));
        row.r[x] = final_rgb.0.clamp(0.0, 1.0);
        row.g[x] = final_rgb.1.clamp(0.0, 1.0);
        row.b[x] = final_rgb.2.clamp(0.0, 1.0);
    }
}

/// Pure-Rust visibility and preset selection state for the top-middle ambient visualization sliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbientSliverState {
    /// Whether the top-middle ambient sliver is currently visible (defaults `true` for the native GPUI vector bar).
    visible: bool,
    /// Currently selected built-in slow ambient preset persisted across restarts (also serves as fallback if a custom ambient is deleted).
    preset: AmbientPreset,
    /// Optional active saved custom ambient slug persisted in `ambient.json`, overriding `preset` while present in `AssetRegistry`.
    custom_ambient_id: Option<String>,
}

impl Default for AmbientSliverState {
    fn default() -> Self {
        Self {
            visible: true,
            preset: AmbientPreset::default(),
            custom_ambient_id: None,
        }
    }
}

impl AmbientSliverState {
    /// Constructs an `AmbientSliverState` with explicit visibility and built-in preset.
    pub const fn new(visible: bool, preset: AmbientPreset) -> Self {
        Self {
            visible,
            preset,
            custom_ambient_id: None,
        }
    }

    /// Attaches an optional saved custom ambient slug to `self` for fluent builder chaining.
    pub fn with_custom_ambient_id(mut self, custom_ambient_id: Option<String>) -> Self {
        self.custom_ambient_id = custom_ambient_id;
        self
    }

    /// Returns `true` when the top-middle ambient sliver is shown.
    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    /// Returns the currently selected built-in ambient visualization preset.
    pub const fn preset(&self) -> AmbientPreset {
        self.preset
    }

    /// Returns the active saved custom ambient slug, or `None` when a built-in preset is active.
    pub fn custom_ambient_id(&self) -> Option<&str> {
        self.custom_ambient_id.as_deref()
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

    /// Selects a specific built-in ambient visualization preset and clears any custom ambient override.
    pub fn set_preset(&mut self, preset: AmbientPreset) {
        self.preset = preset;
        self.custom_ambient_id = None;
    }

    /// Selects or clears a saved custom ambient slug (`None` reverts to the built-in `preset`).
    pub fn set_custom_ambient_id(&mut self, custom_ambient_id: Option<String>) {
        self.custom_ambient_id = custom_ambient_id;
    }

    /// Advances to the next built-in preset and returns it.
    pub fn next_preset(&mut self) -> AmbientPreset {
        self.preset = self.preset.next();
        self.custom_ambient_id = None;
        self.preset
    }

    /// Steps back to the previous built-in preset and returns it.
    pub fn prev_preset(&mut self) -> AmbientPreset {
        self.preset = self.preset.prev();
        self.custom_ambient_id = None;
        self.preset
    }

    /// Returns `true` only when the sliver is both visible and the host window is active.
    pub const fn should_animate(&self, window_is_active: bool) -> bool {
        self.visible && window_is_active
    }

    /// Canonical 6 ambient telemetry state slugs matching `themes/themes.json` (`states`).
    pub const AMBIENT_STATES: [&'static str; 6] = [
        "idle", "thinking", "working", "happy", "alert", "sleeping",
    ];

    /// Resolves `(bg_rgb, state_primary_rgb, accent_rgb)` for one of the 6 canonical ambient states
    /// strictly from the active `ThemeColors` semantic slots (zero hardcoded theme hexes).
    pub const fn state_palette_rgb(state: &str, colors: &ThemeColors) -> ([u8; 3], [u8; 3], [u8; 3]) {
        let bg = unpack_rgb(colors.bg_window);
        let accent = unpack_rgb(colors.accent_primary);
        let primary = match state.as_bytes() {
            b"thinking" => unpack_rgb(colors.border_accent),
            b"working" => unpack_rgb(colors.status_attention),
            b"happy" => unpack_rgb(colors.status_running),
            b"alert" => unpack_rgb(colors.status_error),
            b"sleeping" => blend_rgb_u8(bg, unpack_rgb(colors.border_subtle)),
            _ => unpack_rgb(colors.status_stopped),
        };
        (bg, primary, accent)
    }
}

/// Unpacks a `0xRRGGBB` theme color integer into `[r, g, b]` bytes.
#[inline]
const fn unpack_rgb(color: u32) -> [u8; 3] {
    [
        ((color >> 16) & 0xFF) as u8,
        ((color >> 8) & 0xFF) as u8,
        (color & 0xFF) as u8,
    ]
}

/// Computes a 50/50 midpoint blend between two RGB byte triplets for recessed `sleeping` ambient contrast.
#[inline]
const fn blend_rgb_u8(a: [u8; 3], b: [u8; 3]) -> [u8; 3] {
    [
        ((a[0] as u16 + b[0] as u16) / 2) as u8,
        ((a[1] as u16 + b[1] as u16) / 2) as u8,
        ((a[2] as u16 + b[2] as u16) / 2) as u8,
    ]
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
    if let Some(custom_id) = state.custom_ambient_id() {
        root.insert(
            "custom_ambient_id".into(),
            JsonValue::String(custom_id.to_string()),
        );
    }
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

    let custom_ambient_id = match root.get("custom_ambient_id") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(raw)) => Some(
            validate_custom_ambient_id(raw)
                .map_err(|err| AmbientPersistenceError::Parse(err.to_string()))?,
        ),
        Some(_) => {
            return Err(AmbientPersistenceError::Parse(
                "`custom_ambient_id` must be a string or null".into(),
            ));
        }
    };

    Ok(AmbientSliverState::new(visible, preset).with_custom_ambient_id(custom_ambient_id))
}

/// Loads and parses `ambient.json` from `path`, falling back for 1 release to
/// `~/Library/Application Support/owo-mux/ambient.json` when `path` is canonical and absent (`PROG-074`).
pub fn load_ambient_state(
    path: &Path,
) -> Result<Option<AmbientSliverState>, AmbientPersistenceError> {
    match load_ambient_state_exact(path)? {
        Some(state) => Ok(Some(state)),
        None => match legacy_app_support_fallback_path(path) {
            Some(legacy_path) => load_ambient_state_exact(&legacy_path),
            None => Ok(None),
        },
    }
}

/// Loads and parses `ambient.json` from an exact `path`, rejecting symlinks and non-regular files.
fn load_ambient_state_exact(
    path: &Path,
) -> Result<Option<AmbientSliverState>, AmbientPersistenceError> {
    let Some(raw) = read_regular_text_file_if_exists(path, "ambient.json")
        .map_err(|(context, err)| AmbientPersistenceError::io(context, &err))?
    else {
        return Ok(None);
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
#[allow(clippy::large_enum_variant)]
enum PreparedPresetFrame {
    /// Harmonic Ribbons legacy WASM-parity shader phase in radians.
    HarmonicRibbons(f32),
    /// Topographic Isolines legacy WASM-parity shader phase in radians.
    TopographicIsolines(f32),
    /// Constellation Telemetry legacy WASM-parity shader phase in radians.
    ConstellationTelemetry(f32),
    /// Precision Oscilloscope legacy WASM-parity shader phase in radians.
    PrecisionOscilloscope(f32),
    /// Architectural Horizon legacy pixel frame state.
    ArchitecturalHorizon(AquariumFrame),
    /// Watchmaker Orbital Arcs legacy pixel frame state.
    WatchmakerOrbitalArcs(SpaceFrame),
}

impl PreparedPresetFrame {
    /// Precomputes stack-only frame parameters once per frame for `preset` and `phase_ms`.
    fn new(preset: AmbientPreset, width: usize, height: usize, phase_ms: u64) -> Self {
        let wrapped_ms = phase_ms % PHASE_WRAP_MS;
        let t = (wrapped_ms as f32) * AMBIENT_PHASE_SPEED;
        let aspect = (width as f32) / (height as f32);
        match preset {
            AmbientPreset::HarmonicRibbons => Self::HarmonicRibbons(t),
            AmbientPreset::TopographicIsolines => Self::TopographicIsolines(t),
            AmbientPreset::ConstellationTelemetry => Self::ConstellationTelemetry(t),
            AmbientPreset::PrecisionOscilloscope => Self::PrecisionOscilloscope(t),
            AmbientPreset::ArchitecturalHorizon => {
                Self::ArchitecturalHorizon(AquariumFrame::new(phase_ms, aspect))
            }
            AmbientPreset::WatchmakerOrbitalArcs => {
                Self::WatchmakerOrbitalArcs(SpaceFrame::new(phase_ms, aspect))
            }
        }
    }

    /// Evaluates one RGBA pixel at `(x, y)` inside a `width x height` frame using precomputed state.
    #[inline]
    fn pixel_rgba(&self, x: usize, y: usize, width: usize, height: usize) -> [u8; 4] {
        let u = (x as f32 + 0.5) / (width as f32);
        let v = (y as f32 + 0.5) / (height as f32);
        let (r, g, b) = match *self {
            Self::HarmonicRibbons(t) => render_aurora_drift(u, v, t),
            Self::TopographicIsolines(t) => render_liquid_plasma(u * WIDE_BAR_ASPECT, v, t),
            Self::ConstellationTelemetry(t) => render_breathing_moire(u * WIDE_BAR_ASPECT, v, t),
            Self::PrecisionOscilloscope(t) => render_lava_flow(u * WIDE_BAR_ASPECT, v, t),
            Self::ArchitecturalHorizon(ref frame) => {
                render_aquarium_pixel(u * frame.aspect, v, frame)
            }
            Self::WatchmakerOrbitalArcs(ref frame) => {
                render_space_pixel(u * frame.aspect, v, frame)
            }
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
/// and shares the exact stack-only frame state used by `render_ambient_frame` for all remaining built-in presets.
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

/// Luma (`Y`) red coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform` (`420f` full-range BT.601).
const NV12_Y_R: f32 = 0.298_992_94;
/// Luma (`Y`) green coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_Y_G: f32 = 0.587_016;
/// Luma (`Y`) blue coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_Y_B: f32 = 0.113_991_08;
/// Chroma-blue (`Cb`) red coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_CB_R: f32 = -0.168_731_91;
/// Chroma-blue (`Cb`) green coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_CB_G: f32 = -0.331_273_1;
/// Chroma-blue (`Cb`) blue coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_CB_B: f32 = 0.500_005;
/// Chroma-red (`Cr`) red coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_CR_R: f32 = 0.500_005;
/// Chroma-red (`Cr`) green coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_CR_G: f32 = -0.418_698_98;
/// Chroma-red (`Cr`) blue coefficient inverting GPUI's `shaders.metal` `ycbcrToRGBTransform`.
const NV12_CR_B: f32 = -0.081_306_05;
/// Mid-scale chroma offset mapping centered `[-0.5, +0.5]` `Cb`/`Cr` into unsigned `[0.0, 1.0]`.
const NV12_CHROMA_BIAS: f32 = 0.5;
/// Rounding half-step applied before `as u8` truncation for identical scalar and NEON NV12 quantization.
const NV12_ROUND_HALF: f32 = 0.5;
/// Box-filter reciprocal `1 / 4` averaging a `2x2` RGB pixel block for `4:2:0` chroma subsampling.
const NV12_QUAD_AVERAGE: f32 = 0.25;
/// Minimum vertical coordinate where Aquarium's rippled seabed sand line (`0.88 + 0.03 * fast_sin(..)`) can appear.
const AQUARIUM_SAND_MIN_V: f32 = 0.848;
/// Horizontal half-span covering an Aquarium minnow body (`0.105 * sqrt(1.35)`) and tail (`0.175`).
const AQUARIUM_MINNOW_HALF_X: f32 = 0.18;
/// Maximum vertical offset where an Aquarium minnow body or tail can contribute pixels.
const AQUARIUM_MINNOW_HALF_Y: f32 = 0.075;
/// Space moon visual radius in aspect-scaled coordinates.
const SPACE_MOON_RADIUS: f32 = 0.145;
/// Space ringed planet visual radius in aspect-scaled coordinates.
const SPACE_PLANET_RADIUS: f32 = 0.255;
/// Space ringed planet horizontal bounding half-width in aspect-scaled coordinates.
const SPACE_PLANET_BOUND_X: f32 = 0.65;
/// Space ringed planet vertical bounding half-height in normalized vertical coordinates.
const SPACE_PLANET_BOUND_Y: f32 = 0.40;
/// Space comet head glow cutoff radius in aspect-scaled coordinates.
const SPACE_COMET_HEAD_CUTOFF: f32 = 0.14;
/// Space comet maximum tail half-width margin (`(0.018 + 0.055) * 2.2`).
const SPACE_COMET_TAIL_MARGIN: f32 = 0.165;

/// Stack-allocated floating-point RGB buffers for one horizontal ambient row (`0` heap allocations).
struct RgbRow {
    /// Red channel samples across `0..width`.
    r: [f32; MAX_AMBIENT_WIDTH],
    /// Green channel samples across `0..width`.
    g: [f32; MAX_AMBIENT_WIDTH],
    /// Blue channel samples across `0..width`.
    b: [f32; MAX_AMBIENT_WIDTH],
}

impl RgbRow {
    /// Initializes a zeroed stack-allocated RGB row buffer.
    const fn zeroed() -> Self {
        Self {
            r: [0.0; MAX_AMBIENT_WIDTH],
            g: [0.0; MAX_AMBIENT_WIDTH],
            b: [0.0; MAX_AMBIENT_WIDTH],
        }
    }
}

/// Renders a complete RGBA8 frame using the unhoisted once-per-frame `PreparedPresetFrame` scalar loop.
///
/// Exposed for apples-to-apples scalar-vs-NEON microbenchmarking in `ambient_bench` so Aquarium and Space
/// frame snapshots are constructed once per frame rather than per pixel.
#[doc(hidden)]
pub fn render_ambient_frame_scalar_reference(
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

/// Renders a complete RGBA8 frame into `out_rgba`, returning the byte count written or `None` if invalid.
///
/// Uses hoisted stack-only column tables (`0` heap allocations) and ARM64 NEON `float32x4_t` vectorization
/// with 0-ULP byte-exact parity against `render_ambient_pixel` and the embedded WebAssembly shader.
pub fn render_ambient_frame(
    preset: AmbientPreset,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_rgba: &mut [u8],
) -> Option<usize> {
    render_ambient_frame_packed(preset, width, height, phase_ms, out_rgba, false)
}

/// Renders a complete BGRA8 frame directly into `out_bgra`, returning the byte count written or `None` if invalid.
///
/// Emits BGRA8 in a single pass (`vst4_u8` on ARM64 NEON) with zero post-pass channel swizzle and zero heap allocations.
pub fn render_ambient_frame_bgra(
    preset: AmbientPreset,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_bgra: &mut [u8],
) -> Option<usize> {
    render_ambient_frame_packed(preset, width, height, phase_ms, out_bgra, true)
}

/// Renders a full-range `4:2:0` bi-planar NV12 (`420f`) ambient frame directly into strided `y_plane` and `cbcr_plane`.
///
/// Uses the exact inverse of GPUI's `shaders.metal` `ycbcrToRGBTransform` matrix with `2x2` box-averaged chroma
/// and zero heap allocations. Returns `None` when dimensions are zero, odd, out of range, or plane buffers/strides are too small.
#[allow(clippy::too_many_arguments)]
pub fn render_ambient_nv12_planes(
    preset: AmbientPreset,
    width: usize,
    height: usize,
    phase_ms: u64,
    y_plane: &mut [u8],
    y_stride: usize,
    cbcr_plane: &mut [u8],
    cbcr_stride: usize,
) -> Option<()> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        render_ambient_nv12_planes_impl(
            preset,
            width,
            height,
            phase_ms,
            y_plane,
            y_stride,
            cbcr_plane,
            cbcr_stride,
            true,
        )
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        render_ambient_nv12_planes_impl(
            preset,
            width,
            height,
            phase_ms,
            y_plane,
            y_stride,
            cbcr_plane,
            cbcr_stride,
            false,
        )
    }
}

/// Shared entrypoint dispatching packed RGBA8/BGRA8 rendering to ARM64 NEON or portable scalar synthesis (`RULE-027`).
fn render_ambient_frame_packed(
    preset: AmbientPreset,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_pixels: &mut [u8],
    bgra: bool,
) -> Option<usize> {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    {
        render_ambient_frame_packed_impl(preset, width, height, phase_ms, out_pixels, bgra, true)
    }
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    {
        render_ambient_frame_packed_impl(preset, width, height, phase_ms, out_pixels, bgra, false)
    }
}

/// Validates packed RGBA8/BGRA8 frame geometry and runs hoisted stack-table synthesis with `use_neon` selection.
fn render_ambient_frame_packed_impl(
    preset: AmbientPreset,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_pixels: &mut [u8],
    bgra: bool,
    use_neon: bool,
) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_AMBIENT_WIDTH || height > MAX_AMBIENT_HEIGHT {
        return None;
    }
    let pixel_count = width.checked_mul(height)?;
    let byte_count = pixel_count.checked_mul(BYTES_PER_PIXEL)?;
    if out_pixels.len() < byte_count {
        return None;
    }

    let tables = PreparedFrameTables::new(preset, width, height, phase_ms, use_neon);
    let mut row = RgbRow::zeroed();
    let row_bytes = width * BYTES_PER_PIXEL;
    let height_f32 = height as f32;

    for y in 0..height {
        let v = (y as f32 + 0.5) / height_f32;
        tables.synthesize_row(v, width, &mut row, use_neon);
        let row_out = &mut out_pixels[y * row_bytes..(y + 1) * row_bytes];
        pack_rgb_row_u8(&row, width, row_out, bgra, use_neon);
    }

    Some(byte_count)
}

/// Validates NV12 `420f` plane geometry and synthesizes paired rows directly into strided Y and CbCr planes.
#[allow(clippy::too_many_arguments)]
fn render_ambient_nv12_planes_impl(
    preset: AmbientPreset,
    width: usize,
    height: usize,
    phase_ms: u64,
    y_plane: &mut [u8],
    y_stride: usize,
    cbcr_plane: &mut [u8],
    cbcr_stride: usize,
    use_neon: bool,
) -> Option<()> {
    if width == 0
        || height == 0
        || width > MAX_AMBIENT_WIDTH
        || height > MAX_AMBIENT_HEIGHT
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
    {
        return None;
    }
    if y_stride < width || cbcr_stride < width {
        return None;
    }
    let chroma_height = height / 2;
    let required_y_bytes = y_stride.checked_mul(height)?;
    let required_cbcr_bytes = cbcr_stride.checked_mul(chroma_height)?;
    if y_plane.len() < required_y_bytes || cbcr_plane.len() < required_cbcr_bytes {
        return None;
    }

    let tables = PreparedFrameTables::new(preset, width, height, phase_ms, use_neon);
    let mut row0 = RgbRow::zeroed();
    let mut row1 = RgbRow::zeroed();
    let height_f32 = height as f32;

    for cy in 0..chroma_height {
        let y0 = cy * 2;
        let y1 = y0 + 1;
        let v0 = (y0 as f32 + 0.5) / height_f32;
        let v1 = (y1 as f32 + 0.5) / height_f32;
        tables.synthesize_row(v0, width, &mut row0, use_neon);
        tables.synthesize_row(v1, width, &mut row1, use_neon);

        let y0_start = y0 * y_stride;
        let y1_start = y1 * y_stride;
        let (head_y, tail_y) = y_plane.split_at_mut(y1_start);
        let y0_row = &mut head_y[y0_start..y0_start + width];
        let y1_row = &mut tail_y[..width];
        let cbcr_row = &mut cbcr_plane[cy * cbcr_stride..cy * cbcr_stride + width];

        pack_nv12_row_pair(&row0, &row1, width, y0_row, y1_row, cbcr_row, use_neon);
    }

    Some(())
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
    if md2 < (SPACE_MOON_RADIUS * 1.35) * (SPACE_MOON_RADIUS * 1.35) {
        let dist = md2.sqrt();
        let mask = 1.0 - smoothstep(SPACE_MOON_RADIUS * 0.80, SPACE_MOON_RADIUS * 1.15, dist);
        let nx = mdx / SPACE_MOON_RADIUS;
        let ny = mdy / SPACE_MOON_RADIUS;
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
    if pdx.abs() < SPACE_PLANET_BOUND_X && pdy.abs() < SPACE_PLANET_BOUND_Y {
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
        if pd2 < (SPACE_PLANET_RADIUS * 1.2) * (SPACE_PLANET_RADIUS * 1.2) {
            let dist = pd2.sqrt();
            let mask =
                1.0 - smoothstep(SPACE_PLANET_RADIUS * 0.84, SPACE_PLANET_RADIUS * 1.12, dist);
            let nx = pdx / SPACE_PLANET_RADIUS;
            let ny = pdy / SPACE_PLANET_RADIUS;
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
        if head_d2 < SPACE_COMET_HEAD_CUTOFF * SPACE_COMET_HEAD_CUTOFF {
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

/// Stack-allocated column tables for Aurora Drift hoisting all `(u, t)` waves out of the row loop.
struct AuroraTables {
    /// Primary ribbon centerline per column.
    w1: [f32; MAX_AMBIENT_WIDTH],
    /// Secondary ribbon centerline per column.
    w2: [f32; MAX_AMBIENT_WIDTH],
    /// Tertiary ribbon centerline per column.
    w3: [f32; MAX_AMBIENT_WIDTH],
    /// Horizontal shimmer weight per column.
    shimmer: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated frame constants and column tables for Liquid Plasma.
struct PlasmaTables {
    /// Precomputed `t * 0.52` phase offset.
    t_052: f32,
    /// Precomputed `t * 0.42` phase offset.
    t_042: f32,
    /// Precomputed `t * 0.60` phase offset.
    t_060: f32,
    /// Column-invariant primary wave `fast_sin(ax * 1.15 + t * 0.65)`.
    p1: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant secondary wave term `0.7 * fast_sin(ax * 0.60 + t * 0.30)`.
    p2_x: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant diagonal coordinate `ax * 0.80`.
    ax_080: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant squared radial delta `(ax - 2.25)^2`.
    dx_sq: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated frame constants and column tables for Breathing Moiré.
struct MoireTables {
    /// Frame-invariant breathing frequency multiplier.
    breath: f32,
    /// First focal center Y coordinate.
    cy1: f32,
    /// Second focal center Y coordinate.
    cy2: f32,
    /// Precomputed `t * 0.85` phase offset.
    t_085: f32,
    /// Precomputed `t * 0.75` phase offset.
    t_075: f32,
    /// Precomputed `t * 0.40` phase offset.
    t_040: f32,
    /// Precomputed `t * 0.35` phase offset.
    t_035: f32,
    /// Column-invariant `(ax - cx1)^2`.
    dx1_sq: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant `(ax - cx2)^2`.
    dx2_sq: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant `ax * 3.5`.
    ax_35: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated frame constants and column tables for Lava Flow.
struct LavaTables {
    /// Metaball 0 vertical center.
    b0y: f32,
    /// Metaball 1 vertical center.
    b1y: f32,
    /// Metaball 2 vertical center.
    b2y: f32,
    /// Metaball 3 vertical center.
    b3y: f32,
    /// Column-invariant `(ax - b0x)^2`.
    dx0_sq: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant `(ax - b1x)^2`.
    dx1_sq: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant `(ax - b2x)^2`.
    dx2_sq: [f32; MAX_AMBIENT_WIDTH],
    /// Column-invariant `(ax - b3x)^2`.
    dx3_sq: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated frame state and column tables for Aquarium.
struct AquariumTables {
    /// Precomputed Aquarium entities and periodic events for this frame.
    frame: AquariumFrame,
    /// Aspect-scaled horizontal pixel centers `u * aspect`.
    sx: [f32; MAX_AMBIENT_WIDTH],
    /// Precomputed `sx * 1.45 + secs * 0.62` caustic term per column.
    caustic_a_base: [f32; MAX_AMBIENT_WIDTH],
    /// Precomputed `sx * 2.25 - secs * 0.47` caustic term per column.
    caustic_b_base: [f32; MAX_AMBIENT_WIDTH],
    /// Precomputed seabed contour `0.88 + 0.03 * fast_sin(sx * 1.2 + 0.7)` per column.
    sand_line: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated frame state and column tables for Space.
struct SpaceTables {
    /// Precomputed Space starfield, celestial bodies, and comet state for this frame.
    frame: SpaceFrame,
    /// Aspect-scaled horizontal pixel centers `u * aspect`.
    sx: [f32; MAX_AMBIENT_WIDTH],
    /// Precomputed `sx * 0.45 + secs * 0.14` nebula warp base per column.
    warp_base: [f32; MAX_AMBIENT_WIDTH],
    /// Precomputed `sx * 0.62 - secs * 0.11` nebula A base per column.
    neb_a_base: [f32; MAX_AMBIENT_WIDTH],
    /// Precomputed `sx * 0.48 + secs * 0.08` nebula B base per column.
    neb_b_base: [f32; MAX_AMBIENT_WIDTH],
    /// Precomputed `fast_sin(sx * 0.85 - secs * 0.13 + 1.3)` nebula B factor per column.
    neb_b_sin: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-only hoisted frame and column tables covering all 6 built-in presets with zero heap allocations.
///
/// Kept unboxed intentionally so every ambient frame executes with strictly zero heap allocations.
#[allow(clippy::large_enum_variant)]
enum PreparedFrameTables {
    /// Hoisted tables for `AmbientPreset::HarmonicRibbons`.
    Aurora(AuroraTables),
    /// Hoisted tables for `AmbientPreset::TopographicIsolines`.
    Plasma(PlasmaTables),
    /// Hoisted tables for `AmbientPreset::ConstellationTelemetry`.
    Moire(MoireTables),
    /// Hoisted tables for `AmbientPreset::PrecisionOscilloscope`.
    Lava(LavaTables),
    /// Hoisted tables for `AmbientPreset::ArchitecturalHorizon`.
    Aquarium(AquariumTables),
    /// Hoisted tables for `AmbientPreset::WatchmakerOrbitalArcs`.
    Space(SpaceTables),
}

impl PreparedFrameTables {
    /// Builds stack-only frame constants and column tables once per frame for `preset` and `phase_ms`.
    fn new(
        preset: AmbientPreset,
        width: usize,
        height: usize,
        phase_ms: u64,
        use_neon: bool,
    ) -> Self {
        let wrapped_ms = phase_ms % PHASE_WRAP_MS;
        let t = (wrapped_ms as f32) * AMBIENT_PHASE_SPEED;
        let width_f32 = width as f32;
        let aspect = width_f32 / (height as f32);

        match preset {
            AmbientPreset::HarmonicRibbons => {
                let mut tables = AuroraTables {
                    w1: [0.0; MAX_AMBIENT_WIDTH],
                    w2: [0.0; MAX_AMBIENT_WIDTH],
                    w3: [0.0; MAX_AMBIENT_WIDTH],
                    shimmer: [0.0; MAX_AMBIENT_WIDTH],
                };
                populate_aurora_tables(&mut tables, width, t, use_neon);
                Self::Aurora(tables)
            }
            AmbientPreset::TopographicIsolines => {
                let mut tables = PlasmaTables {
                    t_052: t * 0.52,
                    t_042: t * 0.42,
                    t_060: t * 0.60,
                    p1: [0.0; MAX_AMBIENT_WIDTH],
                    p2_x: [0.0; MAX_AMBIENT_WIDTH],
                    ax_080: [0.0; MAX_AMBIENT_WIDTH],
                    dx_sq: [0.0; MAX_AMBIENT_WIDTH],
                };
                populate_plasma_tables(&mut tables, width, t, use_neon);
                Self::Plasma(tables)
            }
            AmbientPreset::ConstellationTelemetry => {
                let breath = 1.0 + 0.22 * fast_sin(t * 0.55);
                let cx1 = 1.45 + 0.55 * fast_sin(t * 0.31);
                let cy1 = 0.50 + 0.18 * fast_cos(t * 0.27);
                let cx2 = 3.05 + 0.55 * fast_cos(t * 0.29);
                let cy2 = 0.50 + 0.18 * fast_sin(t * 0.23);
                let mut tables = MoireTables {
                    breath,
                    cy1,
                    cy2,
                    t_085: t * 0.85,
                    t_075: t * 0.75,
                    t_040: t * 0.40,
                    t_035: t * 0.35,
                    dx1_sq: [0.0; MAX_AMBIENT_WIDTH],
                    dx2_sq: [0.0; MAX_AMBIENT_WIDTH],
                    ax_35: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    let ax = ((x as f32 + 0.5) / width_f32) * WIDE_BAR_ASPECT;
                    let dx1 = ax - cx1;
                    let dx2 = ax - cx2;
                    tables.dx1_sq[x] = dx1 * dx1;
                    tables.dx2_sq[x] = dx2 * dx2;
                    tables.ax_35[x] = ax * 3.5;
                }
                Self::Moire(tables)
            }
            AmbientPreset::PrecisionOscilloscope => {
                let b0x = 0.90 + 0.75 * fast_sin(t * 0.37);
                let b0y = 0.50 + 0.26 * fast_cos(t * 0.43);
                let b1x = 1.90 + 0.85 * fast_cos(t * 0.31 + 1.1);
                let b1y = 0.50 + 0.28 * fast_sin(t * 0.39 + 0.5);
                let b2x = 2.90 + 0.80 * fast_sin(t * 0.29 + 2.4);
                let b2y = 0.50 + 0.25 * fast_cos(t * 0.35 + 1.8);
                let b3x = 3.70 + 0.65 * fast_cos(t * 0.41 + 3.8);
                let b3y = 0.50 + 0.24 * fast_sin(t * 0.33 + 2.9);
                let mut tables = LavaTables {
                    b0y,
                    b1y,
                    b2y,
                    b3y,
                    dx0_sq: [0.0; MAX_AMBIENT_WIDTH],
                    dx1_sq: [0.0; MAX_AMBIENT_WIDTH],
                    dx2_sq: [0.0; MAX_AMBIENT_WIDTH],
                    dx3_sq: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    let ax = ((x as f32 + 0.5) / width_f32) * WIDE_BAR_ASPECT;
                    let d0 = ax - b0x;
                    let d1 = ax - b1x;
                    let d2 = ax - b2x;
                    let d3 = ax - b3x;
                    tables.dx0_sq[x] = d0 * d0;
                    tables.dx1_sq[x] = d1 * d1;
                    tables.dx2_sq[x] = d2 * d2;
                    tables.dx3_sq[x] = d3 * d3;
                }
                Self::Lava(tables)
            }
            AmbientPreset::ArchitecturalHorizon => {
                let frame = AquariumFrame::new(phase_ms, aspect);
                let mut tables = AquariumTables {
                    frame,
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                    caustic_a_base: [0.0; MAX_AMBIENT_WIDTH],
                    caustic_b_base: [0.0; MAX_AMBIENT_WIDTH],
                    sand_line: [0.0; MAX_AMBIENT_WIDTH],
                };
                let secs_062 = frame.secs * 0.62;
                let secs_047 = frame.secs * 0.47;
                for x in 0..width {
                    let sx = ((x as f32 + 0.5) / width_f32) * frame.aspect;
                    tables.sx[x] = sx;
                    tables.caustic_a_base[x] = sx * 1.45 + secs_062;
                    tables.caustic_b_base[x] = sx * 2.25 - secs_047;
                    tables.sand_line[x] = 0.88 + 0.03 * fast_sin(sx * 1.2 + 0.7);
                }
                Self::Aquarium(tables)
            }
            AmbientPreset::WatchmakerOrbitalArcs => {
                let frame = SpaceFrame::new(phase_ms, aspect);
                let mut tables = SpaceTables {
                    frame,
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                    warp_base: [0.0; MAX_AMBIENT_WIDTH],
                    neb_a_base: [0.0; MAX_AMBIENT_WIDTH],
                    neb_b_base: [0.0; MAX_AMBIENT_WIDTH],
                    neb_b_sin: [0.0; MAX_AMBIENT_WIDTH],
                };
                let secs_014 = frame.secs * 0.14;
                let secs_011 = frame.secs * 0.11;
                let secs_008 = frame.secs * 0.08;
                let secs_013 = frame.secs * 0.13;
                for x in 0..width {
                    let sx = ((x as f32 + 0.5) / width_f32) * frame.aspect;
                    tables.sx[x] = sx;
                    tables.warp_base[x] = sx * 0.45 + secs_014;
                    tables.neb_a_base[x] = sx * 0.62 - secs_011;
                    tables.neb_b_base[x] = sx * 0.48 + secs_008;
                    tables.neb_b_sin[x] = fast_sin(sx * 0.85 - secs_013 + 1.3);
                }
                Self::Space(tables)
            }
        }
    }

    /// Synthesizes one horizontal row of unclamped RGB floats at vertical coordinate `v` into `row`.
    fn synthesize_row(&self, v: f32, width: usize, row: &mut RgbRow, use_neon: bool) {
        match self {
            Self::Aurora(tables) => synthesize_aurora_row(tables, v, width, row, use_neon),
            Self::Plasma(tables) => synthesize_plasma_row(tables, v, width, row, use_neon),
            Self::Moire(tables) => synthesize_moire_row(tables, v, width, row, use_neon),
            Self::Lava(tables) => synthesize_lava_row(tables, v, width, row, use_neon),
            Self::Aquarium(tables) => synthesize_aquarium_row(tables, v, width, row, use_neon),
            Self::Space(tables) => synthesize_space_row(tables, v, width, row, use_neon),
        }
    }
}

/// Maps an aspect-scaled horizontal interval `[min_sx, max_sx]` to a conservative column range within `0..width`.
#[inline]
fn sx_span_to_cols(min_sx: f32, max_sx: f32, width: usize, aspect: f32) -> std::ops::Range<usize> {
    if width == 0 || aspect <= f32::EPSILON || max_sx < 0.0 || min_sx > aspect {
        return 0..0;
    }
    let scale = (width as f32) / aspect;
    let raw_start = (min_sx * scale - 0.5).floor();
    let start = if raw_start <= 1.0 {
        0
    } else {
        (raw_start as usize).saturating_sub(1).min(width)
    };
    let raw_end = (max_sx * scale + 0.5).ceil();
    let end = if raw_end <= 0.0 {
        0
    } else {
        ((raw_end as usize).saturating_add(1)).min(width)
    };
    if start >= end { 0..0 } else { start..end }
}

/// Populates Aurora Drift's hoisted column tables using NEON when enabled, finishing any tail in portable scalar math.
fn populate_aurora_tables(tables: &mut AuroraTables, width: usize, t: f32, use_neon: bool) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::populate_aurora_tables_neon(tables, width, t)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };
    let width_f32 = width as f32;
    let t_070 = t * 0.70;
    let t_045 = t * 0.45;
    let t_055 = t * 0.55;
    let t_035 = t * 0.35;
    let t_040 = t * 0.40;
    let t_030 = t * 0.30;
    for x in start_x..width {
        let u = (x as f32 + 0.5) / width_f32;
        tables.w1[x] = 0.50 + 0.24 * fast_sin(u * 4.8 + t_070) + 0.12 * fast_sin(u * 9.2 - t_045);
        tables.w2[x] =
            0.52 + 0.22 * fast_sin(u * 3.6 - t_055 + 1.9) + 0.10 * fast_cos(u * 7.5 + t_035);
        tables.w3[x] = 0.48 + 0.20 * fast_cos(u * 5.4 + t_040 + 3.7);
        tables.shimmer[x] = 0.5 + 0.5 * fast_sin(u * 3.0 + t_030);
    }
}

/// Populates Liquid Plasma's hoisted column tables using NEON when enabled, finishing any tail in portable scalar math.
fn populate_plasma_tables(tables: &mut PlasmaTables, width: usize, t: f32, use_neon: bool) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::populate_plasma_tables_neon(tables, width, t)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };
    let width_f32 = width as f32;
    let t_065 = t * 0.65;
    let t_030 = t * 0.30;
    for x in start_x..width {
        let ax = ((x as f32 + 0.5) / width_f32) * WIDE_BAR_ASPECT;
        tables.p1[x] = fast_sin(ax * 1.15 + t_065);
        tables.p2_x[x] = 0.7 * fast_sin(ax * 0.60 + t_030);
        tables.ax_080[x] = ax * 0.80;
        let dx = ax - 2.25;
        tables.dx_sq[x] = dx * dx;
    }
}

/// Synthesizes one row of Aurora Drift pixels via NEON and finishes any remaining columns in portable scalar math.
fn synthesize_aurora_row(
    tables: &AuroraTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
    use_neon: bool,
) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::synthesize_aurora_row_neon(tables, v, width, row)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };
    for x in start_x..width {
        let d1 = v - tables.w1[x];
        let d2 = v - tables.w2[x];
        let d3 = v - tables.w3[x];
        let g1 = 1.0 / (1.0 + 28.0 * d1 * d1);
        let g2 = 1.0 / (1.0 + 24.0 * d2 * d2);
        let g3 = 1.0 / (1.0 + 32.0 * d3 * d3);
        let shimmer = tables.shimmer[x];
        row.r[x] = 0.04 + 0.10 * g1 + 0.36 * g2 * shimmer + 0.42 * g3 * (1.0 - 0.4 * shimmer);
        row.g[x] = 0.06 + 0.58 * g1 + 0.34 * g2 + 0.14 * g3;
        row.b[x] = 0.11 + 0.42 * g1 + 0.56 * g2 + 0.48 * g3;
    }
}

/// Synthesizes one row of Liquid Plasma pixels via NEON and finishes any remaining columns in portable scalar math.
fn synthesize_plasma_row(
    tables: &PlasmaTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
    use_neon: bool,
) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::synthesize_plasma_row_neon(tables, v, width, row)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };
    let p2_v = v * 3.2 - tables.t_052;
    let v_180 = v * 1.80;
    let dy = v * 2.20 - 1.10;
    let dy_sq = dy * dy;
    for x in start_x..width {
        let p1 = tables.p1[x];
        let p2 = fast_sin(p2_v + tables.p2_x[x]);
        let p3 = fast_sin((tables.ax_080[x] + v_180) + tables.t_042);
        let p4 = fast_sin((tables.dx_sq[x] + dy_sq).sqrt() * 2.40 - tables.t_060);
        let field = (p1 + p2 + p3 + p4) * 0.25;
        let angle = field * PI;
        row.r[x] = 0.26 + 0.26 * fast_sin(angle + 0.40);
        row.g[x] = 0.28 + 0.26 * fast_sin(angle + 2.35);
        row.b[x] = 0.42 + 0.30 * fast_sin(angle + 4.10);
    }
}

/// Synthesizes one row of Breathing Moiré pixels via NEON and finishes any remaining columns in portable scalar math.
fn synthesize_moire_row(
    tables: &MoireTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
    use_neon: bool,
) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::synthesize_moire_row_neon(tables, v, width, row)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };
    let dy1 = (v - tables.cy1) * 1.6;
    let dy1_sq = dy1 * dy1;
    let dy2 = (v - tables.cy2) * 1.6;
    let dy2_sq = dy2 * dy2;
    let v_35 = v * 3.5;
    let breath = tables.breath;
    for x in start_x..width {
        let d1 = (tables.dx1_sq[x] + dy1_sq).sqrt();
        let d2 = (tables.dx2_sq[x] + dy2_sq).sqrt();
        let r1 = fast_sin(d1 * 11.0 * breath - tables.t_085);
        let r2 = fast_sin(d2 * 11.0 * breath + tables.t_075);
        let ax_35 = tables.ax_35[x];
        let lat = fast_sin((ax_35 + v_35) * breath + tables.t_040)
            * fast_sin((ax_35 - v_35) * breath - tables.t_035);
        let moire = 0.5 + 0.5 * (0.45 * r1 * r2 + 0.35 * ((r1 + r2) * 0.5) + 0.20 * lat);
        let glow = moire * moire;
        row.r[x] = 0.06 + 0.22 * moire + 0.24 * glow;
        row.g[x] = 0.10 + 0.40 * moire + 0.28 * glow;
        row.b[x] = 0.18 + 0.46 * moire + 0.26 * glow;
    }
}

/// Synthesizes one row of Lava Flow pixels via NEON and finishes any remaining columns in portable scalar math.
fn synthesize_lava_row(
    tables: &LavaTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
    use_neon: bool,
) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::synthesize_lava_row_neon(tables, v, width, row)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };
    let dy0 = v - tables.b0y;
    let dy1 = v - tables.b1y;
    let dy2 = v - tables.b2y;
    let dy3 = v - tables.b3y;
    let dy0_sq = dy0 * dy0;
    let dy1_sq = dy1 * dy1;
    let dy2_sq = dy2 * dy2;
    let dy3_sq = dy3 * dy3;
    for x in start_x..width {
        let f0 = 0.13 / ((tables.dx0_sq[x] + dy0_sq) + 0.045);
        let f1 = 0.15 / ((tables.dx1_sq[x] + dy1_sq) + 0.045);
        let f2 = 0.14 / ((tables.dx2_sq[x] + dy2_sq) + 0.045);
        let f3 = 0.12 / ((tables.dx3_sq[x] + dy3_sq) + 0.045);
        let field = f0 + f1 + f2 + f3;
        let heat = ((field - 0.55) * 0.58).clamp(0.0, 1.0);
        let core = ((field - 1.55) * 0.75).clamp(0.0, 1.0);
        row.r[x] = 0.08 + 0.68 * heat + 0.22 * core;
        row.g[x] = 0.04 + 0.22 * heat * heat + 0.52 * core;
        row.b[x] = 0.12 + 0.28 * heat * (1.0 - 0.65 * core) + 0.14 * core;
    }
}

/// Synthesizes one row of Aquarium pixels: NEON/scalar water + caustics background followed by span-culled entities.
fn synthesize_aquarium_row(
    tables: &AquariumTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
    use_neon: bool,
) {
    let depth = v.clamp(0.0, 1.0);
    let base_water = lerp_rgb((0.04, 0.28, 0.42), (0.01, 0.07, 0.16), depth);
    let surface_fade = (1.0 - depth) * (1.0 - depth);

    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::synthesize_aquarium_water_row_neon(
            tables,
            depth,
            base_water,
            surface_fade,
            width,
            row,
        )
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };

    if start_x < width {
        let depth_24 = depth * 2.4;
        let depth_18 = depth * 1.8;
        for x in start_x..width {
            let caustic_a = fast_sin(tables.caustic_a_base[x] + depth_24);
            let caustic_b = fast_sin(tables.caustic_b_base[x] - depth_18);
            let c = 0.5 + 0.5 * caustic_a * caustic_b;
            let caustic_ridge = c * c * c;
            let rgb = add_rgb(
                base_water,
                (0.14, 0.42, 0.48),
                caustic_ridge * surface_fade * 0.85,
            );
            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    let frame = &tables.frame;
    if v > AQUARIUM_SAND_MIN_V {
        let v_10 = v * 10.0;
        for x in 0..width {
            let sand_line = tables.sand_line[x];
            if v > sand_line {
                let sand_blend = smoothstep(sand_line, sand_line + 0.06, v);
                let ripple = 0.5 + 0.5 * fast_sin(tables.sx[x] * 3.8 + v_10);
                let sand_rgb = (0.16 + 0.05 * ripple, 0.18 + 0.04 * ripple, 0.14);
                let rgb = lerp_rgb((row.r[x], row.g[x], row.b[x]), sand_rgb, sand_blend);
                row.r[x] = rgb.0;
                row.g[x] = rgb.1;
                row.b[x] = rgb.2;
            }
        }
    }

    let height_from_bed = 1.0 - v;
    if height_from_bed > 0.0 {
        for (spec, &anchor_x) in AQUARIUM_KELP_SPECS.iter().zip(frame.kelp_x.iter()) {
            if height_from_bed <= spec.height {
                let norm_h = height_from_bed / spec.height;
                let sway = 0.15
                    * norm_h
                    * fast_sin(frame.secs * spec.sway_speed + spec.phase + norm_h * 4.2);
                let center_x = anchor_x + sway;
                let blade_w = spec.half_width * (1.0 - 0.55 * norm_h);
                let max_dist = blade_w * 1.35;
                let frond = (
                    0.05 * spec.tint,
                    (0.32 + 0.20 * norm_h) * spec.tint,
                    (0.20 + 0.08 * norm_h) * spec.tint,
                );
                let cols = sx_span_to_cols(
                    center_x - max_dist,
                    center_x + max_dist,
                    width,
                    frame.aspect,
                );
                for x in cols {
                    let dist = (tables.sx[x] - center_x).abs();
                    if dist < max_dist {
                        let coverage = 1.0 - smoothstep(blade_w * 0.45, max_dist, dist);
                        let rgb = lerp_rgb((row.r[x], row.g[x], row.b[x]), frond, coverage * 0.85);
                        row.r[x] = rgb.0;
                        row.g[x] = rgb.1;
                        row.b[x] = rgb.2;
                    }
                }
            }
        }
    }

    if frame.school_active {
        for minnow in &frame.minnows {
            let ly = v - minnow.cy;
            if ly.abs() > AQUARIUM_MINNOW_HALF_Y {
                continue;
            }
            let ly_norm_sq = (ly / 0.048) * (ly / 0.048);
            let shimmer = if ly < 0.0 {
                (0.68, 0.94, 1.00)
            } else {
                (0.42, 0.78, 0.92)
            };
            let cols = sx_span_to_cols(
                minnow.cx - AQUARIUM_MINNOW_HALF_X,
                minnow.cx + AQUARIUM_MINNOW_HALF_X,
                width,
                frame.aspect,
            );
            for x in cols {
                let lx = (tables.sx[x] - minnow.cx) * minnow.dir;
                let body_d = (lx / 0.105) * (lx / 0.105) + ly_norm_sq;
                if body_d < 1.35 {
                    let mask = (1.0 - smoothstep(0.55, 1.35, body_d)) * minnow.alpha;
                    let rgb = lerp_rgb((row.r[x], row.g[x], row.b[x]), shimmer, mask * 0.92);
                    row.r[x] = rgb.0;
                    row.g[x] = rgb.1;
                    row.b[x] = rgb.2;
                } else if (-0.175..-0.075).contains(&lx) {
                    let tail_half = 0.015 + (-0.075 - lx) * 0.55;
                    let td = ly.abs();
                    if td < tail_half {
                        let tail_mask = (1.0 - td / tail_half) * minnow.alpha * 0.75;
                        let rgb = lerp_rgb(
                            (row.r[x], row.g[x], row.b[x]),
                            (0.50, 0.86, 0.96),
                            tail_mask,
                        );
                        row.r[x] = rgb.0;
                        row.g[x] = rgb.1;
                        row.b[x] = rgb.2;
                    }
                }
            }
        }
    }

    for fish in &frame.fish {
        let ly = v - fish.cy;
        if ly.abs() > fish.ry * 1.8 {
            continue;
        }
        let max_dx = fish.rx * 2.2;
        let tail_start = -fish.rx * 0.72;
        let tail_end = -fish.rx * 1.55;
        let tail_rgb = lerp_rgb(fish.body_rgb, fish.stripe_rgb, 0.45);
        let ny = ly / fish.ry;
        let ny_sq = ny * ny;
        let shading = 0.78 + 0.26 * (1.0 - (ny + 0.4).clamp(0.0, 1.0));
        let eye_dy = ly + fish.ry * 0.16;
        let eye_dy_sq = eye_dy * eye_dy;
        let eye_r2 = (fish.ry * 0.28) * (fish.ry * 0.28);
        let cols = sx_span_to_cols(fish.cx - max_dx, fish.cx + max_dx, width, frame.aspect);

        for x in cols {
            let lx = (tables.sx[x] - fish.cx) * fish.dir;
            if lx.abs() > max_dx {
                continue;
            }
            let mut rgb = (row.r[x], row.g[x], row.b[x]);

            if lx >= tail_end && lx <= tail_start {
                let tail_t = (tail_start - lx) / (tail_start - tail_end);
                let tail_half = fish.ry * (0.28 + 0.75 * tail_t);
                let tail_dy = (ly - fish.tail_wag * tail_t).abs();
                if tail_dy < tail_half {
                    let tail_alpha = 1.0 - smoothstep(tail_half * 0.5, tail_half, tail_dy);
                    rgb = lerp_rgb(rgb, tail_rgb, tail_alpha * 0.85);
                }
            }

            let nx = lx / fish.rx;
            let body_r2 = nx * nx + ny_sq;
            if body_r2 < 1.25 {
                let mask = 1.0 - smoothstep(0.65, 1.25, body_r2);
                let stripe = smoothstep(0.28, 0.0, (nx + 0.05).abs()) * 0.72;
                let base = lerp_rgb(fish.body_rgb, fish.stripe_rgb, stripe);
                let mut color = (base.0 * shading, base.1 * shading, base.2 * shading);

                let eye_dx = lx - fish.rx * 0.44;
                let eye_d2 = eye_dx * eye_dx + eye_dy_sq;
                if eye_d2 < eye_r2 {
                    color = (0.04, 0.06, 0.10);
                }
                rgb = lerp_rgb(rgb, color, mask);
            }

            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    for bubble in &frame.bubbles {
        blend_aquarium_bubble_row(tables, v, width, bubble, row);
    }
    if frame.burst_active {
        for bubble in &frame.burst_bubbles {
            blend_aquarium_bubble_row(tables, v, width, bubble, row);
        }
    }
}

/// Blends one rising Aquarium bubble onto the columns intersecting its bounding box on row `v`.
#[inline]
fn blend_aquarium_bubble_row(
    tables: &AquariumTables,
    v: f32,
    width: usize,
    bubble: &AquariumBubble,
    row: &mut RgbRow,
) {
    if bubble.alpha <= 0.01 {
        return;
    }
    let dy = v - bubble.cy;
    let outer = bubble.radius * 1.35;
    if dy * dy >= outer * outer {
        return;
    }
    let cols = sx_span_to_cols(
        bubble.cx - outer,
        bubble.cx + outer,
        width,
        tables.frame.aspect,
    );
    for x in cols {
        let rgb = blend_aquarium_bubble((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, bubble);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one row of Space pixels: NEON/scalar nebula drift followed by row- and span-culled celestial bodies.
fn synthesize_space_row(
    tables: &SpaceTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
    use_neon: bool,
) {
    let frame = &tables.frame;
    let neb_a_cos_v = fast_cos(v * 3.1 + frame.secs * 0.09);

    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::synthesize_space_nebula_row_neon(tables, v, neb_a_cos_v, width, row)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };

    if start_x < width {
        let v_19 = v * 1.9;
        let v_22 = v * 2.2;
        for x in start_x..width {
            let mut rgb = (0.018, 0.022, 0.058);
            let warp = 0.55 * fast_sin(tables.warp_base[x] + v_19);
            let neb_a = 0.5 + 0.5 * fast_sin(tables.neb_a_base[x] + warp) * neb_a_cos_v;
            let neb_b = 0.5 + 0.5 * fast_cos(tables.neb_b_base[x] - v_22) * tables.neb_b_sin[x];
            let cloud_a = neb_a * neb_a;
            let cloud_b = neb_b * neb_b;
            rgb = add_rgb(rgb, (0.26, 0.08, 0.36), cloud_a * 0.62);
            rgb = add_rgb(rgb, (0.05, 0.22, 0.42), cloud_b * 0.64);
            rgb = add_rgb(rgb, (0.22, 0.10, 0.20), cloud_a * cloud_b * 0.45);
            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    for star in &frame.stars {
        let dy = v - star.cy;
        let cutoff = star.radius * 2.4;
        let cutoff_sq = cutoff * cutoff;
        let dy_sq = dy * dy;
        if dy_sq >= cutoff_sq {
            continue;
        }
        let r_sq = star.radius * star.radius;
        let cols = sx_span_to_cols(star.cx - cutoff, star.cx + cutoff, width, frame.aspect);
        for x in cols {
            let dx = tables.sx[x] - star.cx;
            let d2 = dx * dx + dy_sq;
            if d2 < cutoff_sq {
                let norm_d2 = d2 / r_sq;
                let glow = 1.0 / (1.0 + 3.8 * norm_d2);
                let core = 1.0 - smoothstep(0.0, 0.75, norm_d2);
                let weight = (0.48 * glow + 0.65 * core) * star.brightness;
                let rgb = add_rgb((row.r[x], row.g[x], row.b[x]), star.rgb, weight);
                row.r[x] = rgb.0;
                row.g[x] = rgb.1;
                row.b[x] = rgb.2;
            }
        }
    }

    let mdy = v - frame.moon_y;
    let moon_cutoff = SPACE_MOON_RADIUS * 1.35;
    let moon_cutoff_sq = moon_cutoff * moon_cutoff;
    let mdy_sq = mdy * mdy;
    if mdy_sq < moon_cutoff_sq {
        let ny = mdy / SPACE_MOON_RADIUS;
        let cols = sx_span_to_cols(
            frame.moon_x - moon_cutoff,
            frame.moon_x + moon_cutoff,
            width,
            frame.aspect,
        );
        for x in cols {
            let mdx = tables.sx[x] - frame.moon_x;
            let md2 = mdx * mdx + mdy_sq;
            if md2 < moon_cutoff_sq {
                let dist = md2.sqrt();
                let mask =
                    1.0 - smoothstep(SPACE_MOON_RADIUS * 0.80, SPACE_MOON_RADIUS * 1.15, dist);
                let nx = mdx / SPACE_MOON_RADIUS;
                let lit = smoothstep(-0.25, 0.75, -nx * 0.78 - ny * 0.48);
                let crater = 0.92 + 0.08 * fast_sin(nx * 5.0 + ny * 4.0);
                let moon_rgb = (
                    (0.14 + 0.68 * lit) * crater,
                    (0.16 + 0.72 * lit) * crater,
                    (0.24 + 0.70 * lit) * crater,
                );
                let rgb = lerp_rgb((row.r[x], row.g[x], row.b[x]), moon_rgb, mask);
                row.r[x] = rgb.0;
                row.g[x] = rgb.1;
                row.b[x] = rgb.2;
            }
        }
    }

    let pdy = v - frame.planet_y;
    if pdy.abs() < SPACE_PLANET_BOUND_Y {
        let pdy_sq = pdy * pdy;
        let cols = sx_span_to_cols(
            frame.planet_x - SPACE_PLANET_BOUND_X,
            frame.planet_x + SPACE_PLANET_BOUND_X,
            width,
            frame.aspect,
        );
        for x in cols {
            let pdx = tables.sx[x] - frame.planet_x;
            if pdx.abs() >= SPACE_PLANET_BOUND_X {
                continue;
            }
            let mut rgb = (row.r[x], row.g[x], row.b[x]);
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

            let pd2 = pdx * pdx + pdy_sq;
            if pd2 < (SPACE_PLANET_RADIUS * 1.2) * (SPACE_PLANET_RADIUS * 1.2) {
                let dist = pd2.sqrt();
                let mask =
                    1.0 - smoothstep(SPACE_PLANET_RADIUS * 0.84, SPACE_PLANET_RADIUS * 1.12, dist);
                let nx = pdx / SPACE_PLANET_RADIUS;
                let ny = pdy / SPACE_PLANET_RADIUS;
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

            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    if frame.comet.active && frame.comet.intensity > 0.01 {
        let rel_y = v - frame.comet.head_y;
        let tail_end_x = frame.comet.head_x - frame.comet.dir_x * frame.comet.tail_len;
        let min_sx = frame.comet.head_x.min(tail_end_x)
            - SPACE_COMET_TAIL_MARGIN.max(SPACE_COMET_HEAD_CUTOFF);
        let max_sx = frame.comet.head_x.max(tail_end_x)
            + SPACE_COMET_TAIL_MARGIN.max(SPACE_COMET_HEAD_CUTOFF);
        let cols = sx_span_to_cols(min_sx, max_sx, width, frame.aspect);
        for x in cols {
            let rel_x = tables.sx[x] - frame.comet.head_x;
            let along = -(rel_x * frame.comet.dir_x + rel_y * frame.comet.dir_y);
            let perp = (-rel_x * frame.comet.dir_y + rel_y * frame.comet.dir_x).abs();
            let mut rgb = (row.r[x], row.g[x], row.b[x]);

            let head_d2 = rel_x * rel_x + rel_y * rel_y;
            if head_d2 < SPACE_COMET_HEAD_CUTOFF * SPACE_COMET_HEAD_CUTOFF {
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
            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }
}

/// Converts a 24-bit `0xRRGGBB` color integer into normalized `(r, g, b)` floats in `[0.0, 1.0]`.
#[inline]
fn rgb_u32_to_f32(rgb: u32) -> (f32, f32, f32) {
    let r = ((rgb >> 16) & 0xFF) as f32 / MAX_CHANNEL_F32;
    let g = ((rgb >> 8) & 0xFF) as f32 / MAX_CHANNEL_F32;
    let b = (rgb & 0xFF) as f32 / MAX_CHANNEL_F32;
    (r, g, b)
}

/// Deterministic splitmix64 step returning a unit float in `[0.0, 1.0)` for custom ambient particle layout.
#[inline]
fn deterministic_unit_f32(seed: u64, salt: u64) -> f32 {
    let mut z = seed
        .wrapping_add(salt.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let mantissa = (z >> 40) as u32;
    (mantissa as f32) / 16_777_216.0
}

/// Evaluates the sorted vertical background gradient stops at normalized vertical coordinate `v`.
#[inline]
fn eval_custom_gradient(stops: &[AmbientGradientStop], v: f32) -> (f32, f32, f32) {
    let Some(first) = stops.first() else {
        return (0.04, 0.06, 0.11);
    };
    if stops.len() == 1 || v <= first.pos {
        return rgb_u32_to_f32(first.color);
    }
    for window in stops.windows(2) {
        let a = window[0];
        let b = window[1];
        if v <= b.pos {
            let span = (b.pos - a.pos).max(f32::EPSILON);
            let t = ((v - a.pos) / span).clamp(0.0, 1.0);
            return lerp_rgb(rgb_u32_to_f32(a.color), rgb_u32_to_f32(b.color), t);
        }
    }
    stops
        .last()
        .map_or((0.04, 0.06, 0.11), |stop| rgb_u32_to_f32(stop.color))
}

/// Evaluates one pixel of a declarative `CustomAmbientSpec` at normalized `(u, v)` and `phase_ms`.
fn eval_custom_ambient_rgb(
    spec: &CustomAmbientSpec,
    u: f32,
    v: f32,
    aspect: f32,
    phase_ms: u64,
) -> (f32, f32, f32) {
    let wrapped_ms = phase_ms % PHASE_WRAP_MS;
    let secs = (wrapped_ms as f32) * MS_TO_SECS * spec.speed;
    let t = (wrapped_ms as f32) * AMBIENT_PHASE_SPEED * spec.speed;
    let ax = u * aspect;
    let mut rgb = eval_custom_gradient(&spec.gradient, v);

    for layer in &spec.layers {
        let color = rgb_u32_to_f32(layer.color);
        let energy = match layer.kind {
            AmbientLayerKind::Wave => {
                let wave_y = layer.y_center
                    + layer.amplitude
                        * fast_sin(u * layer.frequency + t * layer.speed + layer.phase)
                    + 0.45
                        * layer.amplitude
                        * fast_cos(
                            u * (layer.frequency * 1.7) - t * (layer.speed * 0.65) + layer.phase,
                        );
                let dy = v - wave_y;
                let glow = 1.0 / (1.0 + layer.sharpness * dy * dy);
                glow * layer.opacity
            }
            AmbientLayerKind::Nebula => {
                let n1 = fast_sin(ax * (layer.frequency * 0.45) + t * layer.speed + layer.phase);
                let n2 = fast_cos(
                    v * (layer.frequency * 1.3) - t * (layer.speed * 0.7)
                        + 0.7 * fast_sin(ax * 0.35 + layer.phase),
                );
                let cloud = (0.5 + 0.25 * (n1 + n2)).clamp(0.0, 1.0);
                let band = 1.0 - smoothstep(0.0, 0.85, (v - layer.y_center).abs());
                cloud * cloud * (0.35 + 0.65 * band) * layer.opacity
            }
            AmbientLayerKind::Caustic => {
                let c1 = fast_sin(ax * layer.frequency + secs * layer.speed + layer.phase);
                let c2 = fast_cos(
                    ax * (layer.frequency * 0.72) - v * 4.2 - secs * (layer.speed * 0.8)
                        + layer.phase,
                );
                let shimmer =
                    ((0.5 + 0.5 * c1 * c2).max(0.0)).powf(layer.sharpness.clamp(1.0, 6.0));
                let depth_fade = (1.0 - v * (0.75 - 0.35 * layer.y_center)).clamp(0.15, 1.0);
                shimmer * depth_fade * layer.opacity
            }
        };
        rgb = add_rgb(rgb, color, energy);
    }

    for (group_idx, group) in spec.particles.iter().enumerate() {
        let color = rgb_u32_to_f32(group.color);
        let dir = if group.direction < 0.0 { -1.0 } else { 1.0 };
        let wrap_margin = group.size * 2.5 + 0.15;
        let span_x = aspect + wrap_margin * 2.0;

        for idx in 0..group.count {
            let salt = ((group_idx as u64) << 16) ^ (idx as u64);
            let r0 = deterministic_unit_f32(group.seed, salt.wrapping_mul(3).wrapping_add(1));
            let r1 = deterministic_unit_f32(group.seed, salt.wrapping_mul(3).wrapping_add(2));
            let r2 = deterministic_unit_f32(group.seed, salt.wrapping_mul(3).wrapping_add(3));
            let size = group.size * (0.7 + 0.6 * r2);

            match group.motion {
                AmbientParticleMotion::Drift => {
                    let cx = wrap_positive(
                        r0 * span_x + dir * secs * group.speed * (0.6 + 0.8 * r2),
                        span_x,
                    ) - wrap_margin;
                    let cy = 0.12 + 0.76 * r1 + 0.04 * fast_sin(secs * 0.7 + r0 * TAU);
                    let dx = ax - cx;
                    let dy = v - cy;
                    let d2 = dx * dx + dy * dy;
                    let cutoff = size * 2.5;
                    if d2 < cutoff * cutoff {
                        let norm = d2 / (size * size).max(1e-5);
                        let twinkle = 0.65 + 0.35 * fast_sin(secs * (1.8 + r1 * 2.5) + r0 * TAU);
                        let glow = 1.0 / (1.0 + 3.6 * norm);
                        let core = 1.0 - smoothstep(0.0, 0.8, norm);
                        rgb = add_rgb(
                            rgb,
                            color,
                            (0.45 * glow + 0.65 * core) * twinkle * group.opacity,
                        );
                    }
                }
                AmbientParticleMotion::Swim => {
                    let cx = wrap_positive(
                        r0 * span_x + dir * secs * group.speed * (0.75 + 0.5 * r2),
                        span_x,
                    ) - wrap_margin;
                    let cy = 0.18 + 0.64 * r1 + 0.06 * fast_sin(secs * 1.4 + r0 * TAU);
                    let rx = size * 1.85;
                    let ry = size * 0.85;
                    let dx = (ax - cx) * dir;
                    let dy = v - cy;
                    if dx.abs() < rx * 2.2 && dy.abs() < ry * 1.8 {
                        let body = (dx / rx) * (dx / rx) + (dy / ry) * (dy / ry);
                        if body < 1.15 {
                            let mask = 1.0 - smoothstep(0.7, 1.15, body);
                            rgb = lerp_rgb(rgb, color, mask * group.opacity.min(1.0));
                        } else if dx < -rx * 0.65 && dx > -rx * 1.75 {
                            let wag = 0.18 * ry * fast_sin(secs * 7.0 + r0 * TAU);
                            let tail_t = ((-dx) - rx * 0.65) / (rx * 1.1);
                            let tail_half = ry * (0.25 + 0.75 * tail_t);
                            if (dy - wag).abs() < tail_half {
                                let mask =
                                    1.0 - smoothstep(tail_half * 0.4, tail_half, (dy - wag).abs());
                                rgb = lerp_rgb(rgb, color, mask * group.opacity.min(1.0) * 0.85);
                            }
                        }
                    }
                }
                AmbientParticleMotion::Float => {
                    let base_x = (0.06 + 0.88 * r0) * aspect;
                    let cy =
                        1.12 - wrap_positive(r1 + secs * group.speed * (0.22 + 0.25 * r2), 1.24);
                    let cx = base_x + 0.08 * fast_sin(secs * 1.5 + r0 * TAU + cy * 4.0);
                    let dx = ax - cx;
                    let dy = v - cy;
                    let d2 = dx * dx + dy * dy;
                    let cutoff = size * 1.6;
                    if d2 < cutoff * cutoff {
                        let dist = d2.sqrt();
                        let rim = smoothstep(size * 0.55, size * 0.95, dist)
                            * (1.0 - smoothstep(size * 0.95, size * 1.35, dist));
                        let fill = (1.0 - smoothstep(0.0, size * 1.0, dist)) * 0.28;
                        rgb = add_rgb(rgb, color, (rim + fill) * group.opacity);
                    }
                }
            }
        }
    }

    for (event_idx, event) in spec.events.iter().enumerate() {
        let shifted = phase_ms.wrapping_add(
            event
                .period_ms
                .saturating_sub(event.offset_ms % event.period_ms),
        );
        let cycle_index = shifted / event.period_ms;
        let cycle_ms = shifted % event.period_ms;
        if cycle_ms >= event.duration_ms {
            continue;
        }
        let progress = (cycle_ms as f32) / (event.duration_ms as f32);
        let fade = smoothstep(0.0, 0.15, progress) * (1.0 - smoothstep(0.75, 1.0, progress));
        if fade <= 0.005 {
            continue;
        }
        let color = rgb_u32_to_f32(event.color);
        let anchor_rand = deterministic_unit_f32(cycle_index, (event_idx as u64).wrapping_add(11));

        match event.kind {
            AmbientEventKind::Streak => {
                let start_x = (0.08 + 0.52 * anchor_rand) * aspect;
                let travel_x = 0.42 * aspect;
                let head_x = start_x + travel_x * progress;
                let head_y = 0.14 + 0.62 * progress;
                let dir_len = (travel_x * travel_x + 0.62 * 0.62).sqrt();
                let dir_x = travel_x / dir_len;
                let dir_y = 0.62 / dir_len;
                let rel_x = ax - head_x;
                let rel_y = v - head_y;
                let along = -(rel_x * dir_x + rel_y * dir_y);
                let perp = (-rel_x * dir_y + rel_y * dir_x).abs();
                let head_d2 = rel_x * rel_x + rel_y * rel_y;
                let head_cutoff = event.size * 3.5;
                if head_d2 < head_cutoff * head_cutoff {
                    let head_glow = 1.0 / (1.0 + 220.0 * head_d2);
                    rgb = add_rgb(
                        rgb,
                        (1.0, 0.99, 0.97),
                        head_glow * 1.2 * event.intensity * fade,
                    );
                }
                let tail_len = 0.85 + 0.45 * anchor_rand;
                if along >= 0.0 && along <= tail_len {
                    let tail_t = 1.0 - along / tail_len;
                    let width_at_t = event.size * (0.4 + 1.4 * tail_t);
                    if perp < width_at_t * 2.2 {
                        let radial = 1.0 - smoothstep(0.0, width_at_t * 2.2, perp);
                        rgb = add_rgb(
                            rgb,
                            color,
                            radial * tail_t * tail_t * event.intensity * fade,
                        );
                    }
                }
            }
            AmbientEventKind::Burst => {
                let vent_x = (0.15 + 0.70 * anchor_rand) * aspect;
                for sub in 0..5usize {
                    let sub_delay = (sub as f32) * 0.08;
                    let local_p = ((progress - sub_delay) / (1.0 - sub_delay)).clamp(0.0, 1.0);
                    if local_p <= 0.0 {
                        continue;
                    }
                    let spread = ((sub as f32) - 2.0) * 0.14;
                    let bx =
                        vent_x + spread * local_p + 0.04 * fast_sin(local_p * TAU + sub as f32);
                    let by = 0.92 - 0.82 * local_p;
                    let dx = ax - bx;
                    let dy = v - by;
                    let d2 = dx * dx + dy * dy;
                    let r = event.size * (0.75 + 0.35 * (1.0 - local_p));
                    if d2 < r * r * 4.0 {
                        let norm = d2 / (r * r).max(1e-5);
                        let glow = 1.0 / (1.0 + 3.2 * norm);
                        rgb = add_rgb(rgb, color, glow * event.intensity * fade);
                    }
                }
            }
        }
    }

    rgb
}

/// Synthesizes one horizontal float RGB row for a declarative `CustomAmbientSpec`.
fn synthesize_custom_ambient_row(
    spec: &CustomAmbientSpec,
    v: f32,
    width: usize,
    aspect: f32,
    phase_ms: u64,
    row: &mut RgbRow,
) {
    let inv_w = 1.0 / (width as f32);
    for x in 0..width {
        let u = (x as f32 + 0.5) * inv_w;
        let (r, g, b) = eval_custom_ambient_rgb(spec, u, v, aspect, phase_ms);
        row.r[x] = r;
        row.g[x] = g;
        row.b[x] = b;
    }
}

/// Renders one RGBA8 pixel for a declarative `CustomAmbientSpec` at `(x, y)` inside a `width x height` frame.
pub fn render_custom_ambient_pixel(
    spec: &CustomAmbientSpec,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    phase_ms: u64,
) -> [u8; 4] {
    if width == 0 || height == 0 {
        return FALLBACK_PIXEL_RGBA;
    }
    let u = (x as f32 + 0.5) / (width as f32);
    let v = (y as f32 + 0.5) / (height as f32);
    let aspect = (width as f32) / (height as f32);
    let (r, g, b) = eval_custom_ambient_rgb(spec, u, v, aspect, phase_ms);
    [
        channel_to_u8(r),
        channel_to_u8(g),
        channel_to_u8(b),
        OPAQUE_ALPHA,
    ]
}

/// Shared packed RGBA8/BGRA8 renderer for a declarative `CustomAmbientSpec`, reusing NEON row packing (`RULE-027`).
fn render_custom_ambient_frame_packed(
    spec: &CustomAmbientSpec,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_pixels: &mut [u8],
    bgra: bool,
) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_AMBIENT_WIDTH || height > MAX_AMBIENT_HEIGHT {
        return None;
    }
    let pixel_count = width.checked_mul(height)?;
    let byte_count = pixel_count.checked_mul(BYTES_PER_PIXEL)?;
    if out_pixels.len() < byte_count {
        return None;
    }
    let use_neon = cfg!(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ));
    let mut row = RgbRow::zeroed();
    let row_bytes = width * BYTES_PER_PIXEL;
    let height_f32 = height as f32;
    let aspect = (width as f32) / height_f32;
    for y in 0..height {
        let v = (y as f32 + 0.5) / height_f32;
        synthesize_custom_ambient_row(spec, v, width, aspect, phase_ms, &mut row);
        let row_out = &mut out_pixels[y * row_bytes..(y + 1) * row_bytes];
        pack_rgb_row_u8(&row, width, row_out, bgra, use_neon);
    }
    Some(byte_count)
}

/// Renders a complete RGBA8 frame for a declarative `CustomAmbientSpec`, returning bytes written or `None` if invalid.
pub fn render_custom_ambient_frame(
    spec: &CustomAmbientSpec,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_rgba: &mut [u8],
) -> Option<usize> {
    render_custom_ambient_frame_packed(spec, width, height, phase_ms, out_rgba, false)
}

/// Renders a complete BGRA8 frame for a declarative `CustomAmbientSpec`, returning bytes written or `None` if invalid.
pub fn render_custom_ambient_frame_bgra(
    spec: &CustomAmbientSpec,
    width: usize,
    height: usize,
    phase_ms: u64,
    out_bgra: &mut [u8],
) -> Option<usize> {
    render_custom_ambient_frame_packed(spec, width, height, phase_ms, out_bgra, true)
}

/// Renders a full-range `4:2:0` bi-planar NV12 (`420f`) frame for a declarative `CustomAmbientSpec` into strided Y/CbCr planes.
#[allow(clippy::too_many_arguments)]
pub fn render_custom_ambient_nv12_planes(
    spec: &CustomAmbientSpec,
    width: usize,
    height: usize,
    phase_ms: u64,
    y_plane: &mut [u8],
    y_stride: usize,
    cbcr_plane: &mut [u8],
    cbcr_stride: usize,
) -> Option<()> {
    if width == 0
        || height == 0
        || width > MAX_AMBIENT_WIDTH
        || height > MAX_AMBIENT_HEIGHT
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
    {
        return None;
    }
    if y_stride < width || cbcr_stride < width {
        return None;
    }
    let chroma_height = height / 2;
    let required_y_bytes = y_stride.checked_mul(height)?;
    let required_cbcr_bytes = cbcr_stride.checked_mul(chroma_height)?;
    if y_plane.len() < required_y_bytes || cbcr_plane.len() < required_cbcr_bytes {
        return None;
    }
    let use_neon = cfg!(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ));
    let mut row0 = RgbRow::zeroed();
    let mut row1 = RgbRow::zeroed();
    let height_f32 = height as f32;
    let aspect = (width as f32) / height_f32;
    for cy in 0..chroma_height {
        let y0 = cy * 2;
        let y1 = y0 + 1;
        let v0 = (y0 as f32 + 0.5) / height_f32;
        let v1 = (y1 as f32 + 0.5) / height_f32;
        synthesize_custom_ambient_row(spec, v0, width, aspect, phase_ms, &mut row0);
        synthesize_custom_ambient_row(spec, v1, width, aspect, phase_ms, &mut row1);

        let y0_start = y0 * y_stride;
        let y1_start = y1 * y_stride;
        let (head_y, tail_y) = y_plane.split_at_mut(y1_start);
        let y0_row = &mut head_y[y0_start..y0_start + width];
        let y1_row = &mut tail_y[..width];
        let cbcr_row = &mut cbcr_plane[cy * cbcr_stride..cy * cbcr_stride + width];
        pack_nv12_row_pair(&row0, &row1, width, y0_row, y1_row, cbcr_row, use_neon);
    }
    Some(())
}

/// Packs one float RGB row into RGBA8 (`bgra == false`) or BGRA8 (`bgra == true`) bytes.
fn pack_rgb_row_u8(row: &RgbRow, width: usize, out_row: &mut [u8], bgra: bool, use_neon: bool) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let start_x = if use_neon {
        neon::pack_rgb_row_u8_neon(row, width, out_row, bgra)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let start_x = {
        let _ = use_neon;
        0
    };
    for x in start_x..width {
        let off = x * BYTES_PER_PIXEL;
        let r = channel_to_u8(row.r[x]);
        let g = channel_to_u8(row.g[x]);
        let b = channel_to_u8(row.b[x]);
        if bgra {
            out_row[off] = b;
            out_row[off + 1] = g;
            out_row[off + 2] = r;
            out_row[off + 3] = OPAQUE_ALPHA;
        } else {
            out_row[off] = r;
            out_row[off + 1] = g;
            out_row[off + 2] = b;
            out_row[off + 3] = OPAQUE_ALPHA;
        }
    }
}

/// Quantizes a normalized NV12 luma or chroma float in `[0.0, 1.0]` with round-to-nearest `u8`.
#[inline]
fn nv12_channel_to_u8(value: f32) -> u8 {
    let clamped = value.clamp(0.0, 1.0);
    (clamped * MAX_CHANNEL_F32 + NV12_ROUND_HALF) as u8
}

/// Converts one `2x2` RGB pixel pair into four Y bytes and one interleaved `[Cb, Cr]` pair using exact GPUI matrix inversion.
#[inline]
fn pack_nv12_pair_scalar(
    row0: &RgbRow,
    row1: &RgbRow,
    x: usize,
    y0_row: &mut [u8],
    y1_row: &mut [u8],
    cbcr_row: &mut [u8],
) {
    let r00 = row0.r[x].clamp(0.0, 1.0);
    let g00 = row0.g[x].clamp(0.0, 1.0);
    let b00 = row0.b[x].clamp(0.0, 1.0);
    let r01 = row0.r[x + 1].clamp(0.0, 1.0);
    let g01 = row0.g[x + 1].clamp(0.0, 1.0);
    let b01 = row0.b[x + 1].clamp(0.0, 1.0);
    let r10 = row1.r[x].clamp(0.0, 1.0);
    let g10 = row1.g[x].clamp(0.0, 1.0);
    let b10 = row1.b[x].clamp(0.0, 1.0);
    let r11 = row1.r[x + 1].clamp(0.0, 1.0);
    let g11 = row1.g[x + 1].clamp(0.0, 1.0);
    let b11 = row1.b[x + 1].clamp(0.0, 1.0);

    y0_row[x] = nv12_channel_to_u8((NV12_Y_R * r00 + NV12_Y_G * g00) + NV12_Y_B * b00);
    y0_row[x + 1] = nv12_channel_to_u8((NV12_Y_R * r01 + NV12_Y_G * g01) + NV12_Y_B * b01);
    y1_row[x] = nv12_channel_to_u8((NV12_Y_R * r10 + NV12_Y_G * g10) + NV12_Y_B * b10);
    y1_row[x + 1] = nv12_channel_to_u8((NV12_Y_R * r11 + NV12_Y_G * g11) + NV12_Y_B * b11);

    let r_avg = ((r00 + r10) + (r01 + r11)) * NV12_QUAD_AVERAGE;
    let g_avg = ((g00 + g10) + (g01 + g11)) * NV12_QUAD_AVERAGE;
    let b_avg = ((b00 + b10) + (b01 + b11)) * NV12_QUAD_AVERAGE;

    let cb = ((NV12_CB_R * r_avg + NV12_CB_G * g_avg) + NV12_CB_B * b_avg) + NV12_CHROMA_BIAS;
    let cr = ((NV12_CR_R * r_avg + NV12_CR_G * g_avg) + NV12_CR_B * b_avg) + NV12_CHROMA_BIAS;
    cbcr_row[x] = nv12_channel_to_u8(cb);
    cbcr_row[x + 1] = nv12_channel_to_u8(cr);
}

/// Converts a pair of synthesized RGB float rows into full-range `420f` Y and interleaved CbCr rows.
fn pack_nv12_row_pair(
    row0: &RgbRow,
    row1: &RgbRow,
    width: usize,
    y0_row: &mut [u8],
    y1_row: &mut [u8],
    cbcr_row: &mut [u8],
    use_neon: bool,
) {
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    ))]
    let mut x = if use_neon {
        neon::pack_nv12_row_pair_neon(row0, row1, width, y0_row, y1_row, cbcr_row)
    } else {
        0
    };
    #[cfg(not(all(
        target_arch = "aarch64",
        target_endian = "little",
        target_feature = "neon"
    )))]
    let mut x = {
        let _ = use_neon;
        0
    };
    while x + 2 <= width {
        pack_nv12_pair_scalar(row0, row1, x, y0_row, y1_row, cbcr_row);
        x += 2;
    }
}

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod neon {
    use std::arch::aarch64::{
        float32x4_t, uint8x8_t, uint8x8x4_t, uint32x4_t, vabsq_f32, vaddq_f32, vcombine_u16,
        vcvtq_u32_f32, vdivq_f32, vdup_n_u8, vdup_n_u16, vdupq_n_f32, vget_lane_u32,
        vgetq_lane_u32, vld1q_f32, vmaxq_f32, vminq_f32, vmovn_u16, vmovn_u32, vmulq_f32,
        vpaddq_f32, vreinterpret_u32_u8, vrndmq_f32, vsqrtq_f32, vst1q_f32, vst4_u8, vsubq_f32,
    };

    use super::{
        AquariumTables, AuroraTables, BYTES_PER_PIXEL, HALF_PI, INV_TAU, LavaTables,
        MAX_AMBIENT_WIDTH, MAX_CHANNEL_F32, MoireTables, NV12_CB_B, NV12_CB_G, NV12_CB_R,
        NV12_CHROMA_BIAS, NV12_CR_B, NV12_CR_G, NV12_CR_R, NV12_QUAD_AVERAGE, NV12_ROUND_HALF,
        NV12_Y_B, NV12_Y_G, NV12_Y_R, OPAQUE_ALPHA, PI, PlasmaTables, RgbRow, SIN_B, SIN_C, SIN_P,
        SpaceTables, TAU, WIDE_BAR_ASPECT,
    };

    /// Number of `f32` pixels evaluated simultaneously per ARM64 NEON `float32x4_t` vector.
    const VEC_LANES: usize = 4;
    /// Number of pixels packed per single `vst4_u8` interleaved 4-channel store.
    const PACK_LANES: usize = 8;
    /// Column index offsets `[0.5, 1.5, 2.5, 3.5]` added to base column `x` for pixel-center `u`.
    const LANE_OFFSETS: [f32; VEC_LANES] = [0.5, 1.5, 2.5, 3.5];

    /// Evaluates `fast_sin` across 4 `f32` lanes using IEEE-754 exact ops (no FMA contraction) for 0-ULP scalar parity.
    ///
    /// # Safety
    /// Requires `aarch64` with NEON (guaranteed by module `cfg`). Operates exclusively on register values.
    #[inline(always)]
    unsafe fn fast_sin_v4(x: float32x4_t) -> float32x4_t {
        unsafe {
            let wrapped_turns = vmulq_f32(x, vdupq_n_f32(INV_TAU));
            let centered_turns = vsubq_f32(
                wrapped_turns,
                vrndmq_f32(vaddq_f32(wrapped_turns, vdupq_n_f32(0.5))),
            );
            let angle = vmulq_f32(centered_turns, vdupq_n_f32(TAU));
            let term1 = vmulq_f32(vdupq_n_f32(SIN_B), angle);
            let term2 = vmulq_f32(vmulq_f32(vdupq_n_f32(SIN_C), angle), vabsq_f32(angle));
            let rough = vaddq_f32(term1, term2);
            let rough_sq = vmulq_f32(rough, vabsq_f32(rough));
            let diff = vsubq_f32(rough_sq, rough);
            vaddq_f32(vmulq_f32(vdupq_n_f32(SIN_P), diff), rough)
        }
    }

    /// Evaluates `fast_cos` across 4 `f32` lanes as `fast_sin_v4(x + HALF_PI)` for 0-ULP scalar parity.
    ///
    /// # Safety
    /// Requires `aarch64` with NEON (guaranteed by module `cfg`). Operates exclusively on register values.
    #[inline(always)]
    unsafe fn fast_cos_v4(x: float32x4_t) -> float32x4_t {
        unsafe { fast_sin_v4(vaddq_f32(x, vdupq_n_f32(HALF_PI))) }
    }

    /// Clamps 4 `f32` values into `[0.0, 1.0]` identically to `f32::clamp(0.0, 1.0)` for finite shader outputs.
    ///
    /// # Safety
    /// Requires `aarch64` with NEON (guaranteed by module `cfg`).
    #[inline(always)]
    unsafe fn clamp_unit_v4(val: float32x4_t, zero: float32x4_t, one: float32x4_t) -> float32x4_t {
        unsafe { vminq_f32(vmaxq_f32(val, zero), one) }
    }

    /// Quantizes 4 `f32` channels in `[0.0, 1.0]` to `u32` bytes (`0..=255`) with truncation matching `channel_to_u8`.
    ///
    /// # Safety
    /// Requires `aarch64` with NEON (guaranteed by module `cfg`).
    #[inline(always)]
    unsafe fn channel_to_u32_v4(
        val: float32x4_t,
        zero: float32x4_t,
        one: float32x4_t,
        max_ch: float32x4_t,
    ) -> uint32x4_t {
        unsafe {
            let clamped = clamp_unit_v4(val, zero, one);
            vcvtq_u32_f32(vmulq_f32(clamped, max_ch))
        }
    }

    /// Quantizes 4 normalized NV12 channels with `+ 0.5` rounding into 4 packed little-endian `u8` bytes.
    ///
    /// # Safety
    /// Requires `aarch64` with NEON (guaranteed by module `cfg`).
    #[inline(always)]
    unsafe fn nv12_to_u32_bytes(
        val: float32x4_t,
        zero: float32x4_t,
        one: float32x4_t,
        max_ch: float32x4_t,
        round_half: float32x4_t,
    ) -> [u8; 4] {
        unsafe {
            let clamped = clamp_unit_v4(val, zero, one);
            let quantized = vcvtq_u32_f32(vaddq_f32(vmulq_f32(clamped, max_ch), round_half));
            let narrowed16 = vcombine_u16(vmovn_u32(quantized), vdup_n_u16(0));
            let narrowed8 = vmovn_u16(narrowed16);
            vget_lane_u32::<0>(vreinterpret_u32_u8(narrowed8)).to_ne_bytes()
        }
    }

    /// Populates Aurora Drift's column tables 4 columns at a time using NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw `vst1q_f32` writes within `[f32; MAX_AMBIENT_WIDTH]`.
    pub(super) fn populate_aurora_tables_neon(
        tables: &mut AuroraTables,
        width: usize,
        t: f32,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let width_f32 = width as f32;
        let t_070 = t * 0.70;
        let t_045 = t * 0.45;
        let t_055 = t * 0.55;
        let t_035 = t * 0.35;
        let t_040 = t * 0.40;
        let t_030 = t * 0.30;

        let mut x = 0usize;
        unsafe {
            let offsets = vld1q_f32(LANE_OFFSETS.as_ptr());
            let w_vec = vdupq_n_f32(width_f32);
            let c_050 = vdupq_n_f32(0.50);
            let c_052 = vdupq_n_f32(0.52);
            let c_048 = vdupq_n_f32(0.48);
            let c_024 = vdupq_n_f32(0.24);
            let c_012 = vdupq_n_f32(0.12);
            let c_022 = vdupq_n_f32(0.22);
            let c_010 = vdupq_n_f32(0.10);
            let c_020 = vdupq_n_f32(0.20);
            let c_48 = vdupq_n_f32(4.8);
            let c_92 = vdupq_n_f32(9.2);
            let c_36 = vdupq_n_f32(3.6);
            let c_75 = vdupq_n_f32(7.5);
            let c_54 = vdupq_n_f32(5.4);
            let c_30 = vdupq_n_f32(3.0);
            let c_19 = vdupq_n_f32(1.9);
            let c_37 = vdupq_n_f32(3.7);
            let vt_070 = vdupq_n_f32(t_070);
            let vt_045 = vdupq_n_f32(t_045);
            let vt_055 = vdupq_n_f32(t_055);
            let vt_035 = vdupq_n_f32(t_035);
            let vt_040 = vdupq_n_f32(t_040);
            let vt_030 = vdupq_n_f32(t_030);

            while x + VEC_LANES <= width {
                let u = vdivq_f32(vaddq_f32(vdupq_n_f32(x as f32), offsets), w_vec);
                let s1a = fast_sin_v4(vaddq_f32(vmulq_f32(u, c_48), vt_070));
                let s1b = fast_sin_v4(vsubq_f32(vmulq_f32(u, c_92), vt_045));
                let w1 = vaddq_f32(
                    vaddq_f32(c_050, vmulq_f32(c_024, s1a)),
                    vmulq_f32(c_012, s1b),
                );

                let s2a = fast_sin_v4(vaddq_f32(vsubq_f32(vmulq_f32(u, c_36), vt_055), c_19));
                let c2b = fast_cos_v4(vaddq_f32(vmulq_f32(u, c_75), vt_035));
                let w2 = vaddq_f32(
                    vaddq_f32(c_052, vmulq_f32(c_022, s2a)),
                    vmulq_f32(c_010, c2b),
                );

                let c3 = fast_cos_v4(vaddq_f32(vaddq_f32(vmulq_f32(u, c_54), vt_040), c_37));
                let w3 = vaddq_f32(c_048, vmulq_f32(c_020, c3));

                let sh = vaddq_f32(
                    c_050,
                    vmulq_f32(c_050, fast_sin_v4(vaddq_f32(vmulq_f32(u, c_30), vt_030))),
                );

                vst1q_f32(tables.w1.as_mut_ptr().add(x), w1);
                vst1q_f32(tables.w2.as_mut_ptr().add(x), w2);
                vst1q_f32(tables.w3.as_mut_ptr().add(x), w3);
                vst1q_f32(tables.shimmer.as_mut_ptr().add(x), sh);
                x += VEC_LANES;
            }
        }
        x
    }

    /// Populates Liquid Plasma's column tables 4 columns at a time using NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw `vst1q_f32` writes within `[f32; MAX_AMBIENT_WIDTH]`.
    pub(super) fn populate_plasma_tables_neon(
        tables: &mut PlasmaTables,
        width: usize,
        t: f32,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let width_f32 = width as f32;
        let t_065 = t * 0.65;
        let t_030 = t * 0.30;

        let mut x = 0usize;
        unsafe {
            let offsets = vld1q_f32(LANE_OFFSETS.as_ptr());
            let w_vec = vdupq_n_f32(width_f32);
            let wide = vdupq_n_f32(WIDE_BAR_ASPECT);
            let c_115 = vdupq_n_f32(1.15);
            let c_060 = vdupq_n_f32(0.60);
            let c_070 = vdupq_n_f32(0.7);
            let c_080 = vdupq_n_f32(0.80);
            let c_225 = vdupq_n_f32(2.25);
            let vt_065 = vdupq_n_f32(t_065);
            let vt_030 = vdupq_n_f32(t_030);

            while x + VEC_LANES <= width {
                let u = vdivq_f32(vaddq_f32(vdupq_n_f32(x as f32), offsets), w_vec);
                let ax = vmulq_f32(u, wide);
                let p1 = fast_sin_v4(vaddq_f32(vmulq_f32(ax, c_115), vt_065));
                let p2_x = vmulq_f32(c_070, fast_sin_v4(vaddq_f32(vmulq_f32(ax, c_060), vt_030)));
                let ax_080 = vmulq_f32(ax, c_080);
                let dx = vsubq_f32(ax, c_225);
                let dx_sq = vmulq_f32(dx, dx);

                vst1q_f32(tables.p1.as_mut_ptr().add(x), p1);
                vst1q_f32(tables.p2_x.as_mut_ptr().add(x), p2_x);
                vst1q_f32(tables.ax_080.as_mut_ptr().add(x), ax_080);
                vst1q_f32(tables.dx_sq.as_mut_ptr().add(x), dx_sq);
                x += VEC_LANES;
            }
        }
        x
    }

    /// Synthesizes one row of Aurora Drift pixels 4 wide in ARM64 NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw NEON loads/stores in bounds.
    pub(super) fn synthesize_aurora_row_neon(
        tables: &AuroraTables,
        v: f32,
        width: usize,
        row: &mut RgbRow,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let mut x = 0usize;
        unsafe {
            let vv = vdupq_n_f32(v);
            let one = vdupq_n_f32(1.0);
            let c_28 = vdupq_n_f32(28.0);
            let c_24 = vdupq_n_f32(24.0);
            let c_32 = vdupq_n_f32(32.0);
            let c_004 = vdupq_n_f32(0.04);
            let c_010 = vdupq_n_f32(0.10);
            let c_036 = vdupq_n_f32(0.36);
            let c_042 = vdupq_n_f32(0.42);
            let c_040 = vdupq_n_f32(0.4);
            let c_006 = vdupq_n_f32(0.06);
            let c_058 = vdupq_n_f32(0.58);
            let c_034 = vdupq_n_f32(0.34);
            let c_014 = vdupq_n_f32(0.14);
            let c_011 = vdupq_n_f32(0.11);
            let c_056 = vdupq_n_f32(0.56);
            let c_048 = vdupq_n_f32(0.48);

            while x + VEC_LANES <= width {
                let d1 = vsubq_f32(vv, vld1q_f32(tables.w1.as_ptr().add(x)));
                let d2 = vsubq_f32(vv, vld1q_f32(tables.w2.as_ptr().add(x)));
                let d3 = vsubq_f32(vv, vld1q_f32(tables.w3.as_ptr().add(x)));
                let shimmer = vld1q_f32(tables.shimmer.as_ptr().add(x));

                let g1 = vdivq_f32(one, vaddq_f32(one, vmulq_f32(vmulq_f32(c_28, d1), d1)));
                let g2 = vdivq_f32(one, vaddq_f32(one, vmulq_f32(vmulq_f32(c_24, d2), d2)));
                let g3 = vdivq_f32(one, vaddq_f32(one, vmulq_f32(vmulq_f32(c_32, d3), d3)));

                let r = vaddq_f32(
                    vaddq_f32(
                        vaddq_f32(c_004, vmulq_f32(c_010, g1)),
                        vmulq_f32(vmulq_f32(c_036, g2), shimmer),
                    ),
                    vmulq_f32(
                        vmulq_f32(c_042, g3),
                        vsubq_f32(one, vmulq_f32(c_040, shimmer)),
                    ),
                );
                let g = vaddq_f32(
                    vaddq_f32(vaddq_f32(c_006, vmulq_f32(c_058, g1)), vmulq_f32(c_034, g2)),
                    vmulq_f32(c_014, g3),
                );
                let b = vaddq_f32(
                    vaddq_f32(vaddq_f32(c_011, vmulq_f32(c_042, g1)), vmulq_f32(c_056, g2)),
                    vmulq_f32(c_048, g3),
                );

                vst1q_f32(row.r.as_mut_ptr().add(x), r);
                vst1q_f32(row.g.as_mut_ptr().add(x), g);
                vst1q_f32(row.b.as_mut_ptr().add(x), b);
                x += VEC_LANES;
            }
        }
        x
    }

    /// Synthesizes one row of Liquid Plasma pixels 4 wide in ARM64 NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw NEON loads/stores in bounds.
    pub(super) fn synthesize_plasma_row_neon(
        tables: &PlasmaTables,
        v: f32,
        width: usize,
        row: &mut RgbRow,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let p2_v = v * 3.2 - tables.t_052;
        let v_180 = v * 1.80;
        let dy = v * 2.20 - 1.10;
        let dy_sq = dy * dy;

        let mut x = 0usize;
        unsafe {
            let vp2_v = vdupq_n_f32(p2_v);
            let vv_180 = vdupq_n_f32(v_180);
            let vt_042 = vdupq_n_f32(tables.t_042);
            let vdy_sq = vdupq_n_f32(dy_sq);
            let c_240 = vdupq_n_f32(2.40);
            let vt_060 = vdupq_n_f32(tables.t_060);
            let c_025 = vdupq_n_f32(0.25);
            let vpi = vdupq_n_f32(PI);
            let c_026 = vdupq_n_f32(0.26);
            let c_028 = vdupq_n_f32(0.28);
            let c_042 = vdupq_n_f32(0.42);
            let c_030 = vdupq_n_f32(0.30);
            let off_r = vdupq_n_f32(0.40);
            let off_g = vdupq_n_f32(2.35);
            let off_b = vdupq_n_f32(4.10);

            while x + VEC_LANES <= width {
                let p1 = vld1q_f32(tables.p1.as_ptr().add(x));
                let p2 = fast_sin_v4(vaddq_f32(vp2_v, vld1q_f32(tables.p2_x.as_ptr().add(x))));
                let p3 = fast_sin_v4(vaddq_f32(
                    vaddq_f32(vld1q_f32(tables.ax_080.as_ptr().add(x)), vv_180),
                    vt_042,
                ));
                let dist = vsqrtq_f32(vaddq_f32(vld1q_f32(tables.dx_sq.as_ptr().add(x)), vdy_sq));
                let p4 = fast_sin_v4(vsubq_f32(vmulq_f32(dist, c_240), vt_060));
                let field = vmulq_f32(vaddq_f32(vaddq_f32(vaddq_f32(p1, p2), p3), p4), c_025);
                let angle = vmulq_f32(field, vpi);

                let r = vaddq_f32(
                    c_026,
                    vmulq_f32(c_026, fast_sin_v4(vaddq_f32(angle, off_r))),
                );
                let g = vaddq_f32(
                    c_028,
                    vmulq_f32(c_026, fast_sin_v4(vaddq_f32(angle, off_g))),
                );
                let b = vaddq_f32(
                    c_042,
                    vmulq_f32(c_030, fast_sin_v4(vaddq_f32(angle, off_b))),
                );

                vst1q_f32(row.r.as_mut_ptr().add(x), r);
                vst1q_f32(row.g.as_mut_ptr().add(x), g);
                vst1q_f32(row.b.as_mut_ptr().add(x), b);
                x += VEC_LANES;
            }
        }
        x
    }

    /// Synthesizes one row of Breathing Moiré pixels 4 wide in ARM64 NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw NEON loads/stores in bounds.
    pub(super) fn synthesize_moire_row_neon(
        tables: &MoireTables,
        v: f32,
        width: usize,
        row: &mut RgbRow,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let dy1 = (v - tables.cy1) * 1.6;
        let dy1_sq = dy1 * dy1;
        let dy2 = (v - tables.cy2) * 1.6;
        let dy2_sq = dy2 * dy2;
        let v_35 = v * 3.5;
        let breath = tables.breath;

        let mut x = 0usize;
        unsafe {
            let vdy1_sq = vdupq_n_f32(dy1_sq);
            let vdy2_sq = vdupq_n_f32(dy2_sq);
            let vv_35 = vdupq_n_f32(v_35);
            let vbreath = vdupq_n_f32(breath);
            let c_11 = vdupq_n_f32(11.0);
            let vt_085 = vdupq_n_f32(tables.t_085);
            let vt_075 = vdupq_n_f32(tables.t_075);
            let vt_040 = vdupq_n_f32(tables.t_040);
            let vt_035 = vdupq_n_f32(tables.t_035);
            let c_05 = vdupq_n_f32(0.5);
            let c_045 = vdupq_n_f32(0.45);
            let c_035 = vdupq_n_f32(0.35);
            let c_020 = vdupq_n_f32(0.20);
            let c_006 = vdupq_n_f32(0.06);
            let c_022 = vdupq_n_f32(0.22);
            let c_024 = vdupq_n_f32(0.24);
            let c_010 = vdupq_n_f32(0.10);
            let c_040 = vdupq_n_f32(0.40);
            let c_028 = vdupq_n_f32(0.28);
            let c_018 = vdupq_n_f32(0.18);
            let c_046 = vdupq_n_f32(0.46);
            let c_026 = vdupq_n_f32(0.26);

            while x + VEC_LANES <= width {
                let d1 = vsqrtq_f32(vaddq_f32(vld1q_f32(tables.dx1_sq.as_ptr().add(x)), vdy1_sq));
                let d2 = vsqrtq_f32(vaddq_f32(vld1q_f32(tables.dx2_sq.as_ptr().add(x)), vdy2_sq));
                let r1 = fast_sin_v4(vsubq_f32(vmulq_f32(vmulq_f32(d1, c_11), vbreath), vt_085));
                let r2 = fast_sin_v4(vaddq_f32(vmulq_f32(vmulq_f32(d2, c_11), vbreath), vt_075));
                let ax_35 = vld1q_f32(tables.ax_35.as_ptr().add(x));
                let lat1 = fast_sin_v4(vaddq_f32(
                    vmulq_f32(vaddq_f32(ax_35, vv_35), vbreath),
                    vt_040,
                ));
                let lat2 = fast_sin_v4(vsubq_f32(
                    vmulq_f32(vsubq_f32(ax_35, vv_35), vbreath),
                    vt_035,
                ));
                let lat = vmulq_f32(lat1, lat2);

                let inner = vaddq_f32(
                    vaddq_f32(
                        vmulq_f32(vmulq_f32(c_045, r1), r2),
                        vmulq_f32(c_035, vmulq_f32(vaddq_f32(r1, r2), c_05)),
                    ),
                    vmulq_f32(c_020, lat),
                );
                let moire = vaddq_f32(c_05, vmulq_f32(c_05, inner));
                let glow = vmulq_f32(moire, moire);

                let r = vaddq_f32(
                    vaddq_f32(c_006, vmulq_f32(c_022, moire)),
                    vmulq_f32(c_024, glow),
                );
                let g = vaddq_f32(
                    vaddq_f32(c_010, vmulq_f32(c_040, moire)),
                    vmulq_f32(c_028, glow),
                );
                let b = vaddq_f32(
                    vaddq_f32(c_018, vmulq_f32(c_046, moire)),
                    vmulq_f32(c_026, glow),
                );

                vst1q_f32(row.r.as_mut_ptr().add(x), r);
                vst1q_f32(row.g.as_mut_ptr().add(x), g);
                vst1q_f32(row.b.as_mut_ptr().add(x), b);
                x += VEC_LANES;
            }
        }
        x
    }

    /// Synthesizes one row of Lava Flow pixels 4 wide in ARM64 NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw NEON loads/stores in bounds.
    pub(super) fn synthesize_lava_row_neon(
        tables: &LavaTables,
        v: f32,
        width: usize,
        row: &mut RgbRow,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let dy0 = v - tables.b0y;
        let dy1 = v - tables.b1y;
        let dy2 = v - tables.b2y;
        let dy3 = v - tables.b3y;
        let dy0_sq = dy0 * dy0;
        let dy1_sq = dy1 * dy1;
        let dy2_sq = dy2 * dy2;
        let dy3_sq = dy3 * dy3;

        let mut x = 0usize;
        unsafe {
            let zero = vdupq_n_f32(0.0);
            let one = vdupq_n_f32(1.0);
            let vdy0_sq = vdupq_n_f32(dy0_sq);
            let vdy1_sq = vdupq_n_f32(dy1_sq);
            let vdy2_sq = vdupq_n_f32(dy2_sq);
            let vdy3_sq = vdupq_n_f32(dy3_sq);
            let c_0045 = vdupq_n_f32(0.045);
            let c_013 = vdupq_n_f32(0.13);
            let c_015 = vdupq_n_f32(0.15);
            let c_014 = vdupq_n_f32(0.14);
            let c_012 = vdupq_n_f32(0.12);
            let c_055 = vdupq_n_f32(0.55);
            let c_058 = vdupq_n_f32(0.58);
            let c_155 = vdupq_n_f32(1.55);
            let c_075 = vdupq_n_f32(0.75);
            let c_008 = vdupq_n_f32(0.08);
            let c_068 = vdupq_n_f32(0.68);
            let c_022 = vdupq_n_f32(0.22);
            let c_004 = vdupq_n_f32(0.04);
            let c_052 = vdupq_n_f32(0.52);
            let c_028 = vdupq_n_f32(0.28);
            let c_065 = vdupq_n_f32(0.65);

            while x + VEC_LANES <= width {
                let f0 = vdivq_f32(
                    c_013,
                    vaddq_f32(
                        vaddq_f32(vld1q_f32(tables.dx0_sq.as_ptr().add(x)), vdy0_sq),
                        c_0045,
                    ),
                );
                let f1 = vdivq_f32(
                    c_015,
                    vaddq_f32(
                        vaddq_f32(vld1q_f32(tables.dx1_sq.as_ptr().add(x)), vdy1_sq),
                        c_0045,
                    ),
                );
                let f2 = vdivq_f32(
                    c_014,
                    vaddq_f32(
                        vaddq_f32(vld1q_f32(tables.dx2_sq.as_ptr().add(x)), vdy2_sq),
                        c_0045,
                    ),
                );
                let f3 = vdivq_f32(
                    c_012,
                    vaddq_f32(
                        vaddq_f32(vld1q_f32(tables.dx3_sq.as_ptr().add(x)), vdy3_sq),
                        c_0045,
                    ),
                );
                let field = vaddq_f32(vaddq_f32(vaddq_f32(f0, f1), f2), f3);
                let heat = clamp_unit_v4(vmulq_f32(vsubq_f32(field, c_055), c_058), zero, one);
                let core = clamp_unit_v4(vmulq_f32(vsubq_f32(field, c_155), c_075), zero, one);

                let r = vaddq_f32(
                    vaddq_f32(c_008, vmulq_f32(c_068, heat)),
                    vmulq_f32(c_022, core),
                );
                let g = vaddq_f32(
                    vaddq_f32(c_004, vmulq_f32(vmulq_f32(c_022, heat), heat)),
                    vmulq_f32(c_052, core),
                );
                let b = vaddq_f32(
                    vaddq_f32(
                        c_012,
                        vmulq_f32(
                            vmulq_f32(c_028, heat),
                            vsubq_f32(one, vmulq_f32(c_065, core)),
                        ),
                    ),
                    vmulq_f32(c_014, core),
                );

                vst1q_f32(row.r.as_mut_ptr().add(x), r);
                vst1q_f32(row.g.as_mut_ptr().add(x), g);
                vst1q_f32(row.b.as_mut_ptr().add(x), b);
                x += VEC_LANES;
            }
        }
        x
    }

    /// Synthesizes one row of Aquarium water + caustic ridges 4 wide in ARM64 NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw NEON loads/stores in bounds.
    pub(super) fn synthesize_aquarium_water_row_neon(
        tables: &AquariumTables,
        depth: f32,
        base_water: (f32, f32, f32),
        surface_fade: f32,
        width: usize,
        row: &mut RgbRow,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let depth_24 = depth * 2.4;
        let depth_18 = depth * 1.8;

        let mut x = 0usize;
        unsafe {
            let zero = vdupq_n_f32(0.0);
            let c_05 = vdupq_n_f32(0.5);
            let vdepth_24 = vdupq_n_f32(depth_24);
            let vdepth_18 = vdupq_n_f32(depth_18);
            let vfade = vdupq_n_f32(surface_fade);
            let c_085 = vdupq_n_f32(0.85);
            let base_r = vdupq_n_f32(base_water.0);
            let base_g = vdupq_n_f32(base_water.1);
            let base_b = vdupq_n_f32(base_water.2);
            let glow_r = vdupq_n_f32(0.14);
            let glow_g = vdupq_n_f32(0.42);
            let glow_b = vdupq_n_f32(0.48);

            while x + VEC_LANES <= width {
                let ca = fast_sin_v4(vaddq_f32(
                    vld1q_f32(tables.caustic_a_base.as_ptr().add(x)),
                    vdepth_24,
                ));
                let cb = fast_sin_v4(vsubq_f32(
                    vld1q_f32(tables.caustic_b_base.as_ptr().add(x)),
                    vdepth_18,
                ));
                let c = vaddq_f32(c_05, vmulq_f32(vmulq_f32(c_05, ca), cb));
                let ridge = vmulq_f32(vmulq_f32(c, c), c);
                let weight = vmaxq_f32(vmulq_f32(vmulq_f32(ridge, vfade), c_085), zero);

                vst1q_f32(
                    row.r.as_mut_ptr().add(x),
                    vaddq_f32(base_r, vmulq_f32(glow_r, weight)),
                );
                vst1q_f32(
                    row.g.as_mut_ptr().add(x),
                    vaddq_f32(base_g, vmulq_f32(glow_g, weight)),
                );
                vst1q_f32(
                    row.b.as_mut_ptr().add(x),
                    vaddq_f32(base_b, vmulq_f32(glow_b, weight)),
                );
                x += VEC_LANES;
            }
        }
        x
    }

    /// Synthesizes one row of Space cosmic nebula background 4 wide in ARM64 NEON and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!` enforces `width <= MAX_AMBIENT_WIDTH`, keeping all raw NEON loads/stores in bounds.
    pub(super) fn synthesize_space_nebula_row_neon(
        tables: &SpaceTables,
        v: f32,
        neb_a_cos_v: f32,
        width: usize,
        row: &mut RgbRow,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        let v_19 = v * 1.9;
        let v_22 = v * 2.2;

        let mut x = 0usize;
        unsafe {
            let zero = vdupq_n_f32(0.0);
            let c_05 = vdupq_n_f32(0.5);
            let c_055 = vdupq_n_f32(0.55);
            let vv_19 = vdupq_n_f32(v_19);
            let vv_22 = vdupq_n_f32(v_22);
            let vcos_v = vdupq_n_f32(neb_a_cos_v);
            let base_r = vdupq_n_f32(0.018);
            let base_g = vdupq_n_f32(0.022);
            let base_b = vdupq_n_f32(0.058);
            let a_r = vdupq_n_f32(0.26);
            let a_g = vdupq_n_f32(0.08);
            let a_b = vdupq_n_f32(0.36);
            let b_r = vdupq_n_f32(0.05);
            let b_g = vdupq_n_f32(0.22);
            let b_b = vdupq_n_f32(0.42);
            let ab_r = vdupq_n_f32(0.22);
            let ab_g = vdupq_n_f32(0.10);
            let ab_b = vdupq_n_f32(0.20);
            let c_062 = vdupq_n_f32(0.62);
            let c_064 = vdupq_n_f32(0.64);
            let c_045 = vdupq_n_f32(0.45);

            while x + VEC_LANES <= width {
                let warp = vmulq_f32(
                    c_055,
                    fast_sin_v4(vaddq_f32(
                        vld1q_f32(tables.warp_base.as_ptr().add(x)),
                        vv_19,
                    )),
                );
                let sin_a = fast_sin_v4(vaddq_f32(
                    vld1q_f32(tables.neb_a_base.as_ptr().add(x)),
                    warp,
                ));
                let neb_a = vaddq_f32(c_05, vmulq_f32(vmulq_f32(c_05, sin_a), vcos_v));

                let cos_b = fast_cos_v4(vsubq_f32(
                    vld1q_f32(tables.neb_b_base.as_ptr().add(x)),
                    vv_22,
                ));
                let neb_b = vaddq_f32(
                    c_05,
                    vmulq_f32(
                        vmulq_f32(c_05, cos_b),
                        vld1q_f32(tables.neb_b_sin.as_ptr().add(x)),
                    ),
                );

                let cloud_a = vmulq_f32(neb_a, neb_a);
                let cloud_b = vmulq_f32(neb_b, neb_b);
                let w_a = vmaxq_f32(vmulq_f32(cloud_a, c_062), zero);
                let w_b = vmaxq_f32(vmulq_f32(cloud_b, c_064), zero);
                let w_ab = vmaxq_f32(vmulq_f32(vmulq_f32(cloud_a, cloud_b), c_045), zero);

                let r = vaddq_f32(
                    vaddq_f32(vaddq_f32(base_r, vmulq_f32(a_r, w_a)), vmulq_f32(b_r, w_b)),
                    vmulq_f32(ab_r, w_ab),
                );
                let g = vaddq_f32(
                    vaddq_f32(vaddq_f32(base_g, vmulq_f32(a_g, w_a)), vmulq_f32(b_g, w_b)),
                    vmulq_f32(ab_g, w_ab),
                );
                let b = vaddq_f32(
                    vaddq_f32(vaddq_f32(base_b, vmulq_f32(a_b, w_a)), vmulq_f32(b_b, w_b)),
                    vmulq_f32(ab_b, w_ab),
                );

                vst1q_f32(row.r.as_mut_ptr().add(x), r);
                vst1q_f32(row.g.as_mut_ptr().add(x), g);
                vst1q_f32(row.b.as_mut_ptr().add(x), b);
                x += VEC_LANES;
            }
        }
        x
    }

    /// Packs one float RGB row directly into RGBA8 or BGRA8 bytes via `vst4_u8` and returns the processed pixel count.
    ///
    /// # Safety
    /// Entry `assert!`s enforce `width <= MAX_AMBIENT_WIDTH` and `out_row.len() >= width * BYTES_PER_PIXEL`,
    /// keeping every `vld1q_f32` load and `32`-byte `vst4_u8` store strictly in bounds.
    pub(super) fn pack_rgb_row_u8_neon(
        row: &RgbRow,
        width: usize,
        out_row: &mut [u8],
        bgra: bool,
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        assert!(out_row.len() >= width * BYTES_PER_PIXEL);
        let mut x = 0usize;
        unsafe {
            let zero = vdupq_n_f32(0.0);
            let one = vdupq_n_f32(1.0);
            let max_ch = vdupq_n_f32(MAX_CHANNEL_F32);
            let alpha = vdup_n_u8(OPAQUE_ALPHA);

            let pack8 = |src: &[f32; MAX_AMBIENT_WIDTH], base: usize| -> uint8x8_t {
                let lo = channel_to_u32_v4(vld1q_f32(src.as_ptr().add(base)), zero, one, max_ch);
                let hi = channel_to_u32_v4(
                    vld1q_f32(src.as_ptr().add(base + VEC_LANES)),
                    zero,
                    one,
                    max_ch,
                );
                vmovn_u16(vcombine_u16(vmovn_u32(lo), vmovn_u32(hi)))
            };

            while x + PACK_LANES <= width {
                let r8 = pack8(&row.r, x);
                let g8 = pack8(&row.g, x);
                let b8 = pack8(&row.b, x);
                let interleaved = if bgra {
                    uint8x8x4_t(b8, g8, r8, alpha)
                } else {
                    uint8x8x4_t(r8, g8, b8, alpha)
                };
                vst4_u8(out_row.as_mut_ptr().add(x * BYTES_PER_PIXEL), interleaved);
                x += PACK_LANES;
            }
        }
        x
    }

    /// Converts two synthesized RGB rows into full-range `420f` Y and interleaved CbCr bytes 4 columns at a time and returns the processed column count.
    ///
    /// # Safety
    /// Entry `assert!`s enforce `width <= MAX_AMBIENT_WIDTH` and output slice lengths `>= width`,
    /// keeping all `vld1q_f32` loads and slice writes strictly in bounds.
    pub(super) fn pack_nv12_row_pair_neon(
        row0: &RgbRow,
        row1: &RgbRow,
        width: usize,
        y0_row: &mut [u8],
        y1_row: &mut [u8],
        cbcr_row: &mut [u8],
    ) -> usize {
        assert!(width <= MAX_AMBIENT_WIDTH);
        assert!(y0_row.len() >= width && y1_row.len() >= width && cbcr_row.len() >= width);
        let mut x = 0usize;
        unsafe {
            let zero = vdupq_n_f32(0.0);
            let one = vdupq_n_f32(1.0);
            let max_ch = vdupq_n_f32(MAX_CHANNEL_F32);
            let round_half = vdupq_n_f32(NV12_ROUND_HALF);
            let quad_avg = vdupq_n_f32(NV12_QUAD_AVERAGE);
            let chroma_bias = vdupq_n_f32(NV12_CHROMA_BIAS);
            let yr = vdupq_n_f32(NV12_Y_R);
            let yg = vdupq_n_f32(NV12_Y_G);
            let yb = vdupq_n_f32(NV12_Y_B);
            let cbr = vdupq_n_f32(NV12_CB_R);
            let cbg = vdupq_n_f32(NV12_CB_G);
            let cbb = vdupq_n_f32(NV12_CB_B);
            let crr = vdupq_n_f32(NV12_CR_R);
            let crg = vdupq_n_f32(NV12_CR_G);
            let crb = vdupq_n_f32(NV12_CR_B);

            while x + VEC_LANES <= width {
                let r0 = clamp_unit_v4(vld1q_f32(row0.r.as_ptr().add(x)), zero, one);
                let g0 = clamp_unit_v4(vld1q_f32(row0.g.as_ptr().add(x)), zero, one);
                let b0 = clamp_unit_v4(vld1q_f32(row0.b.as_ptr().add(x)), zero, one);
                let r1 = clamp_unit_v4(vld1q_f32(row1.r.as_ptr().add(x)), zero, one);
                let g1 = clamp_unit_v4(vld1q_f32(row1.g.as_ptr().add(x)), zero, one);
                let b1 = clamp_unit_v4(vld1q_f32(row1.b.as_ptr().add(x)), zero, one);

                let y0 = vaddq_f32(
                    vaddq_f32(vmulq_f32(yr, r0), vmulq_f32(yg, g0)),
                    vmulq_f32(yb, b0),
                );
                let y1 = vaddq_f32(
                    vaddq_f32(vmulq_f32(yr, r1), vmulq_f32(yg, g1)),
                    vmulq_f32(yb, b1),
                );
                y0_row[x..x + VEC_LANES]
                    .copy_from_slice(&nv12_to_u32_bytes(y0, zero, one, max_ch, round_half));
                y1_row[x..x + VEC_LANES]
                    .copy_from_slice(&nv12_to_u32_bytes(y1, zero, one, max_ch, round_half));

                let r_sum = vaddq_f32(r0, r1);
                let g_sum = vaddq_f32(g0, g1);
                let b_sum = vaddq_f32(b0, b1);
                let r_avg = vmulq_f32(vpaddq_f32(r_sum, r_sum), quad_avg);
                let g_avg = vmulq_f32(vpaddq_f32(g_sum, g_sum), quad_avg);
                let b_avg = vmulq_f32(vpaddq_f32(b_sum, b_sum), quad_avg);

                let cb = vaddq_f32(
                    vaddq_f32(
                        vaddq_f32(vmulq_f32(cbr, r_avg), vmulq_f32(cbg, g_avg)),
                        vmulq_f32(cbb, b_avg),
                    ),
                    chroma_bias,
                );
                let cr = vaddq_f32(
                    vaddq_f32(
                        vaddq_f32(vmulq_f32(crr, r_avg), vmulq_f32(crg, g_avg)),
                        vmulq_f32(crb, b_avg),
                    ),
                    chroma_bias,
                );
                let cb_q = vcvtq_u32_f32(vaddq_f32(
                    vmulq_f32(clamp_unit_v4(cb, zero, one), max_ch),
                    round_half,
                ));
                let cr_q = vcvtq_u32_f32(vaddq_f32(
                    vmulq_f32(clamp_unit_v4(cr, zero, one), max_ch),
                    round_half,
                ));
                cbcr_row[x] = vgetq_lane_u32::<0>(cb_q) as u8;
                cbcr_row[x + 1] = vgetq_lane_u32::<0>(cr_q) as u8;
                cbcr_row[x + 2] = vgetq_lane_u32::<1>(cb_q) as u8;
                cbcr_row[x + 3] = vgetq_lane_u32::<1>(cr_q) as u8;

                x += VEC_LANES;
            }
        }
        x
    }
}

#[cfg(test)]
mod parity_tests {
    use super::{
        AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_WIDTH, AmbientPreset, MAX_AMBIENT_WIDTH,
        render_ambient_frame_packed_impl, render_ambient_nv12_planes_impl,
    };

    #[test]
    fn neon_and_portable_scalar_paths_match_byte_for_byte_across_all_presets_and_widths() {
        let dims = [
            (1, 1),
            (2, 2),
            (3, 3),
            (4, 4),
            (5, 3),
            (7, 5),
            (8, 6),
            (10, 4),
            (15, 7),
            (AMBIENT_FRAME_WIDTH, AMBIENT_FRAME_HEIGHT),
            (MAX_AMBIENT_WIDTH, 4),
        ];
        let phases = [0u64, 2_600, 4_200, 5_500, 12_200];

        for &(width, height) in &dims {
            let bytes = width * height * 4;
            let mut rgba_neon = vec![0u8; bytes];
            let mut rgba_scalar = vec![0u8; bytes];
            let mut bgra_neon = vec![0u8; bytes];
            let mut bgra_scalar = vec![0u8; bytes];

            for preset in AmbientPreset::ALL {
                for &phase_ms in &phases {
                    assert_eq!(
                        render_ambient_frame_packed_impl(
                            preset,
                            width,
                            height,
                            phase_ms,
                            &mut rgba_neon,
                            false,
                            true
                        ),
                        Some(bytes)
                    );
                    assert_eq!(
                        render_ambient_frame_packed_impl(
                            preset,
                            width,
                            height,
                            phase_ms,
                            &mut rgba_scalar,
                            false,
                            false
                        ),
                        Some(bytes)
                    );
                    assert_eq!(
                        rgba_neon, rgba_scalar,
                        "RGBA NEON vs scalar diverged for {preset:?} ({width}x{height}) phase={phase_ms}"
                    );

                    assert_eq!(
                        render_ambient_frame_packed_impl(
                            preset,
                            width,
                            height,
                            phase_ms,
                            &mut bgra_neon,
                            true,
                            true
                        ),
                        Some(bytes)
                    );
                    assert_eq!(
                        render_ambient_frame_packed_impl(
                            preset,
                            width,
                            height,
                            phase_ms,
                            &mut bgra_scalar,
                            true,
                            false
                        ),
                        Some(bytes)
                    );
                    assert_eq!(
                        bgra_neon, bgra_scalar,
                        "BGRA NEON vs scalar diverged for {preset:?} ({width}x{height}) phase={phase_ms}"
                    );

                    if width.is_multiple_of(2) && height.is_multiple_of(2) {
                        let y_stride = width + 8;
                        let cbcr_stride = width + 12;
                        let mut y_neon = vec![0u8; y_stride * height];
                        let mut c_neon = vec![0u8; cbcr_stride * (height / 2)];
                        let mut y_scalar = vec![0u8; y_stride * height];
                        let mut c_scalar = vec![0u8; cbcr_stride * (height / 2)];

                        assert_eq!(
                            render_ambient_nv12_planes_impl(
                                preset,
                                width,
                                height,
                                phase_ms,
                                &mut y_neon,
                                y_stride,
                                &mut c_neon,
                                cbcr_stride,
                                true
                            ),
                            Some(())
                        );
                        assert_eq!(
                            render_ambient_nv12_planes_impl(
                                preset,
                                width,
                                height,
                                phase_ms,
                                &mut y_scalar,
                                y_stride,
                                &mut c_scalar,
                                cbcr_stride,
                                false
                            ),
                            Some(())
                        );
                        assert_eq!(
                            y_neon, y_scalar,
                            "NV12 Y NEON vs scalar diverged for {preset:?} ({width}x{height}) phase={phase_ms}"
                        );
                        assert_eq!(
                            c_neon, c_scalar,
                            "NV12 CbCr NEON vs scalar diverged for {preset:?} ({width}x{height}) phase={phase_ms}"
                        );
                    }
                }
            }
        }
    }
}
