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
    /// Calm, meditative abstract fields and atmospheric moods.
    Zen,
    /// Looping illustrated scenes with characters, landmarks, and environmental motion.
    Animation,
    /// Interactive or emergent procedural simulations.
    Simulation,
}

impl AmbientCategory {
    /// Canonical ordered list of all built-in ambient categories.
    pub const ALL: [Self; 3] = [Self::Zen, Self::Animation, Self::Simulation];

    /// Stable snake_case identifier for persisted config and UI routing.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Zen => "zen",
            Self::Animation => "animation",
            Self::Simulation => "simulation",
        }
    }

    /// Parses a snake_case category slug into an `AmbientCategory`.
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim() {
            "zen" => Some(Self::Zen),
            "animation" => Some(Self::Animation),
            "simulation" => Some(Self::Simulation),
            _ => None,
        }
    }

    /// Human-readable display label shown in category headers and pickers.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zen => "Zen",
            Self::Animation => "Animation",
            Self::Simulation => "Simulation",
        }
    }
}

/// Canonical 6 high-DPI native GPUI vector presets rendered in the 56 px Row 1 Col 2 Ambient Top Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VectorAmbientPreset {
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

impl VectorAmbientPreset {
    /// Canonical ordered list of all 6 built-in vector ambient presets.
    pub const ALL: [Self; 6] = [
        Self::HarmonicRibbons,
        Self::TopographicIsolines,
        Self::ConstellationTelemetry,
        Self::PrecisionOscilloscope,
        Self::ArchitecturalHorizon,
        Self::WatchmakerOrbitalArcs,
    ];

    /// Maps an index modulo 6 into its canonical `VectorAmbientPreset`.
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

    /// Stable snake_case identifier for diagnostics and test assertions.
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

    /// Human-readable display label for this vector ambient style.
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
}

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
    /// Miniature industrial factory assembly line with scrolling conveyor, transforming workpieces, hydraulic press, robotic arc welder sparks, and QC laser scanner.
    AssemblyLine,
    /// Retro 2.5D first-person raycaster patrolling a looping sci-fi tech-base corridor with bolted steel, masonry, hazard bulkheads, glowing terminals, and depth-sorted pixel billboards.
    CorridorCrawl,
    /// Weathered medieval stone dungeon archway flanked by iron-bracketed flickering wall torches, drifting embers, and dynamic warm firelight.
    TorchlitDungeon,
    /// Soft twilight glass streaks and drifting warm/cool bokeh ripples.
    RainOnGlass,
    /// Calm ink-blue pond with slow concentric ripples, gliding koi, and drifting lily pads and lotus blossoms.
    KoiPond,
    /// Dark lunar disc with shimmering golden solar corona and drifting dust motes.
    SolarEclipse,
    /// Parallax cyberpunk skyline silhouettes with blinking windows, neon traffic streaks, and slanted rain.
    NeonSkyline,
    /// Silhouetted pines framing flickering campfire light, rising embers, and fireflies under a starry sky.
    CampfireNight,
    /// Conway's cellular automaton on a 160x18 toroidal grid with age-colored glow and periodic reseeding.
    GameOfLife,
    /// Steering-behavior flock (separation, alignment, cohesion) sweeping across the strip with soft trails.
    BoidsFlock,
    /// Colored falling sand grains piling and avalanching across dunes with cycling palettes and pour nozzles.
    Sandpile,
    /// 2D damped wave equation with periodic raindrops, tank wall reflections, and luminous interference patterns.
    WaveTank,
    /// Gray-Scott Turing stripes and spots morphing smoothly across the strip.
    ReactionDiffusion,
    /// Pheromone-following foraging ants weaving glowing trails across dark terrain.
    AntColony,
    /// Miniature N-body gravitational slingshots with luminous orbital trails.
    GravityOrbits,
}

impl AmbientPreset {
    /// Canonical ordered list of all built-in ambient presets.
    pub const ALL: [Self; 21] = [
        Self::AuroraDrift,
        Self::LiquidPlasma,
        Self::BreathingMoire,
        Self::LavaFlow,
        Self::Aquarium,
        Self::Space,
        Self::AssemblyLine,
        Self::CorridorCrawl,
        Self::TorchlitDungeon,
        Self::RainOnGlass,
        Self::KoiPond,
        Self::SolarEclipse,
        Self::NeonSkyline,
        Self::CampfireNight,
        Self::GameOfLife,
        Self::BoidsFlock,
        Self::Sandpile,
        Self::WaveTank,
        Self::ReactionDiffusion,
        Self::AntColony,
        Self::GravityOrbits,
    ];

    /// Stable numeric preset identifier (`0..=20`, with `0..=3` matching the legacy WASM bundle).
    pub const fn id(self) -> u32 {
        match self {
            Self::AuroraDrift => 0,
            Self::LiquidPlasma => 1,
            Self::BreathingMoire => 2,
            Self::LavaFlow => 3,
            Self::Aquarium => 4,
            Self::Space => 5,
            Self::AssemblyLine => 6,
            Self::CorridorCrawl => 7,
            Self::TorchlitDungeon => 8,
            Self::RainOnGlass => 9,
            Self::KoiPond => 10,
            Self::SolarEclipse => 11,
            Self::NeonSkyline => 12,
            Self::CampfireNight => 13,
            Self::GameOfLife => 14,
            Self::BoidsFlock => 15,
            Self::Sandpile => 16,
            Self::WaveTank => 17,
            Self::ReactionDiffusion => 18,
            Self::AntColony => 19,
            Self::GravityOrbits => 20,
        }
    }

    /// Resolves a numeric preset identifier (`0..=20`) back to an `AmbientPreset`.
    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::AuroraDrift),
            1 => Some(Self::LiquidPlasma),
            2 => Some(Self::BreathingMoire),
            3 => Some(Self::LavaFlow),
            4 => Some(Self::Aquarium),
            5 => Some(Self::Space),
            6 => Some(Self::AssemblyLine),
            7 => Some(Self::CorridorCrawl),
            8 => Some(Self::TorchlitDungeon),
            9 => Some(Self::RainOnGlass),
            10 => Some(Self::KoiPond),
            11 => Some(Self::SolarEclipse),
            12 => Some(Self::NeonSkyline),
            13 => Some(Self::CampfireNight),
            14 => Some(Self::GameOfLife),
            15 => Some(Self::BoidsFlock),
            16 => Some(Self::Sandpile),
            17 => Some(Self::WaveTank),
            18 => Some(Self::ReactionDiffusion),
            19 => Some(Self::AntColony),
            20 => Some(Self::GravityOrbits),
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
            Self::AssemblyLine => "assembly_line",
            Self::CorridorCrawl => "corridor_crawl",
            Self::TorchlitDungeon => "torchlit_dungeon",
            Self::RainOnGlass => "rain_on_glass",
            Self::KoiPond => "koi_pond",
            Self::SolarEclipse => "solar_eclipse",
            Self::NeonSkyline => "neon_skyline",
            Self::CampfireNight => "campfire_night",
            Self::GameOfLife => "game_of_life",
            Self::BoidsFlock => "boids_flock",
            Self::Sandpile => "sandpile",
            Self::WaveTank => "wave_tank",
            Self::ReactionDiffusion => "reaction_diffusion",
            Self::AntColony => "ant_colony",
            Self::GravityOrbits => "gravity_orbits",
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
            "assembly_line" => Some(Self::AssemblyLine),
            "corridor_crawl" => Some(Self::CorridorCrawl),
            "torchlit_dungeon" => Some(Self::TorchlitDungeon),
            "rain_on_glass" => Some(Self::RainOnGlass),
            "koi_pond" => Some(Self::KoiPond),
            "solar_eclipse" => Some(Self::SolarEclipse),
            "neon_skyline" => Some(Self::NeonSkyline),
            "campfire_night" => Some(Self::CampfireNight),
            "game_of_life" => Some(Self::GameOfLife),
            "boids_flock" => Some(Self::BoidsFlock),
            "sandpile" => Some(Self::Sandpile),
            "wave_tank" => Some(Self::WaveTank),
            "reaction_diffusion" => Some(Self::ReactionDiffusion),
            "ant_colony" => Some(Self::AntColony),
            "gravity_orbits" => Some(Self::GravityOrbits),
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
            Self::AssemblyLine => "Assembly Line",
            Self::CorridorCrawl => "Corridor Crawl",
            Self::TorchlitDungeon => "Torchlit Dungeon",
            Self::RainOnGlass => "Rain on Glass",
            Self::KoiPond => "Koi Pond",
            Self::SolarEclipse => "Solar Eclipse",
            Self::NeonSkyline => "Neon Skyline",
            Self::CampfireNight => "Campfire Night",
            Self::GameOfLife => "Game of Life",
            Self::BoidsFlock => "Boids Flock",
            Self::Sandpile => "Falling Sand",
            Self::WaveTank => "Wave Tank",
            Self::ReactionDiffusion => "Reaction-Diffusion",
            Self::AntColony => "Ant Colony",
            Self::GravityOrbits => "Gravity Orbits",
        }
    }

    /// Classifies this preset into its `AmbientCategory` (`Zen`, `Animation`, or `Simulation`).
    pub const fn category(self) -> AmbientCategory {
        match self {
            Self::AuroraDrift
            | Self::LiquidPlasma
            | Self::BreathingMoire
            | Self::LavaFlow
            | Self::RainOnGlass
            | Self::KoiPond
            | Self::SolarEclipse => AmbientCategory::Zen,
            Self::Aquarium
            | Self::Space
            | Self::AssemblyLine
            | Self::CorridorCrawl
            | Self::TorchlitDungeon
            | Self::NeonSkyline
            | Self::CampfireNight => AmbientCategory::Animation,
            Self::GameOfLife
            | Self::BoidsFlock
            | Self::Sandpile
            | Self::WaveTank
            | Self::ReactionDiffusion
            | Self::AntColony
            | Self::GravityOrbits => AmbientCategory::Simulation,
        }
    }

    /// Returns the next preset in canonical order, wrapping from `GravityOrbits` to `AuroraDrift`.
    pub const fn next(self) -> Self {
        match self {
            Self::AuroraDrift => Self::LiquidPlasma,
            Self::LiquidPlasma => Self::BreathingMoire,
            Self::BreathingMoire => Self::LavaFlow,
            Self::LavaFlow => Self::Aquarium,
            Self::Aquarium => Self::Space,
            Self::Space => Self::AssemblyLine,
            Self::AssemblyLine => Self::CorridorCrawl,
            Self::CorridorCrawl => Self::TorchlitDungeon,
            Self::TorchlitDungeon => Self::RainOnGlass,
            Self::RainOnGlass => Self::KoiPond,
            Self::KoiPond => Self::SolarEclipse,
            Self::SolarEclipse => Self::NeonSkyline,
            Self::NeonSkyline => Self::CampfireNight,
            Self::CampfireNight => Self::GameOfLife,
            Self::GameOfLife => Self::BoidsFlock,
            Self::BoidsFlock => Self::Sandpile,
            Self::Sandpile => Self::WaveTank,
            Self::WaveTank => Self::ReactionDiffusion,
            Self::ReactionDiffusion => Self::AntColony,
            Self::AntColony => Self::GravityOrbits,
            Self::GravityOrbits => Self::AuroraDrift,
        }
    }

    /// Returns the previous preset in canonical order, wrapping from `AuroraDrift` to `GravityOrbits`.
    pub const fn prev(self) -> Self {
        match self {
            Self::AuroraDrift => Self::GravityOrbits,
            Self::LiquidPlasma => Self::AuroraDrift,
            Self::BreathingMoire => Self::LiquidPlasma,
            Self::LavaFlow => Self::BreathingMoire,
            Self::Aquarium => Self::LavaFlow,
            Self::Space => Self::Aquarium,
            Self::AssemblyLine => Self::Space,
            Self::CorridorCrawl => Self::AssemblyLine,
            Self::TorchlitDungeon => Self::CorridorCrawl,
            Self::RainOnGlass => Self::TorchlitDungeon,
            Self::KoiPond => Self::RainOnGlass,
            Self::SolarEclipse => Self::KoiPond,
            Self::NeonSkyline => Self::SolarEclipse,
            Self::CampfireNight => Self::NeonSkyline,
            Self::GameOfLife => Self::CampfireNight,
            Self::BoidsFlock => Self::GameOfLife,
            Self::Sandpile => Self::BoidsFlock,
            Self::WaveTank => Self::Sandpile,
            Self::ReactionDiffusion => Self::WaveTank,
            Self::AntColony => Self::ReactionDiffusion,
            Self::GravityOrbits => Self::AntColony,
        }
    }

    /// Maps any persisted `AmbientPreset` onto one of the 6 canonical high-DPI `VectorAmbientPreset` styles.
    pub const fn vector_preset(self) -> VectorAmbientPreset {
        VectorAmbientPreset::from_index(self.id())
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
/// Number of workpieces riding along the Assembly Line conveyor at once (5 evenly spaced units fill the wide bar rhythmically).
const ASSEMBLY_WORKPIECE_COUNT: usize = 5;
/// Number of warm overhead industrial pendant lamps illuminating the Assembly Line backdrop.
const ASSEMBLY_LAMP_COUNT: usize = 4;
/// Number of glowing green/amber status indicator beacons mounted along the Assembly Line upper steel beam.
const ASSEMBLY_BEACON_COUNT: usize = 6;
/// Number of deterministic welding sparks launched in gravity arcs during Assembly Line robotic arc welding.
const ASSEMBLY_SPARK_COUNT: usize = 10;
/// Normalized horizontal anchor of the Assembly Line hydraulic stamper/press station (~24% X).
const ASSEMBLY_PRESS_U: f32 = 0.24;
/// Normalized horizontal anchor of the Assembly Line robotic arc welder station (~52% X).
const ASSEMBLY_WELD_U: f32 = 0.52;
/// Normalized horizontal anchor of the Assembly Line QC laser scanner gate (~79% X).
const ASSEMBLY_SCAN_U: f32 = 0.79;
/// Normalized horizontal wrap span for Assembly Line workpieces (`[-0.10, 1.10]` provides smooth off-screen entry and exit).
const ASSEMBLY_WORKPIECE_U_SPAN: f32 = 1.20;
/// Left off-screen entry margin in normalized bar width for Assembly Line workpieces.
const ASSEMBLY_WORKPIECE_U_MIN: f32 = -0.10;
/// Conveyor linear travel speed in normalized bar widths per second (`0.06` yields a 4.0 s cadence between adjacent workpieces).
const ASSEMBLY_BELT_U_SPEED: f32 = 0.06;
/// Initial normalized workpiece phase offset aligning a peak welding spark burst at the 4,200 ms Settings preview timestamp.
const ASSEMBLY_WORKPIECE_U_OFFSET: f32 = 0.128;
/// Top vertical coordinate of the Assembly Line conveyor belt surface (`v = 0.70` dedicates the bottom third to belt, rail, and rollers).
const ASSEMBLY_BELT_TOP_V: f32 = 0.70;
/// Bottom vertical coordinate of the Assembly Line vulcanized conveyor belt surface before the steel side rail.
const ASSEMBLY_BELT_BOTTOM_V: f32 = 0.805;
/// Bottom vertical coordinate of the Assembly Line metallic side rail above the rotating rollers.
const ASSEMBLY_RAIL_BOTTOM_V: f32 = 0.868;
/// Horizontal spacing between Assembly Line conveyor belt tread cleats in aspect-scaled units.
const ASSEMBLY_TREAD_PITCH: f32 = 0.30;
/// Horizontal spacing between Assembly Line under-belt rotating rollers in aspect-scaled units.
const ASSEMBLY_ROLLER_PITCH: f32 = 0.56;
/// Vertical center coordinate of the Assembly Line rotating under-belt rollers.
const ASSEMBLY_ROLLER_CENTER_V: f32 = 0.935;
/// Radius of each Assembly Line rotating under-belt roller in vertical/aspect-scaled units.
const ASSEMBLY_ROLLER_RADIUS: f32 = 0.064;
/// Half-width of each Assembly Line workpiece chassis in aspect-scaled units.
const ASSEMBLY_WORKPIECE_HALF_W: f32 = 0.255;
/// Normalized horizontal positions of the 4 warm overhead factory light cones in Assembly Line.
const ASSEMBLY_LAMP_ANCHORS: [f32; ASSEMBLY_LAMP_COUNT] = [0.12, 0.38, 0.65, 0.91];
/// Normalized horizontal positions of the 6 upper-beam green/amber status beacons clear of the 3 station mounts.
const ASSEMBLY_BEACON_ANCHORS: [f32; ASSEMBLY_BEACON_COUNT] = [0.06, 0.16, 0.38, 0.66, 0.88, 0.95];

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
    /// Precomputed Assembly Line factory stations, workpieces, crane, and welding sparks for this frame.
    AssemblyLine(AssemblyLineFrame),
    /// Precomputed Corridor Crawl patrol camera pose and depth-sorted pixel billboards for this frame.
    CorridorCrawl(CorridorCrawlFrame),
    /// Precomputed Torchlit Dungeon twin wall torches, corridor sconces, and rising embers for this frame.
    TorchlitDungeon(TorchlitDungeonFrame),
    /// Precomputed Rain on Glass bokeh orbs, raindrop streaks, and glass ripples for this frame.
    RainOnGlass(RainOnGlassFrame),
    /// Precomputed Koi Pond ripples, gliding koi, and drifting lily pads for this frame.
    KoiPond(KoiPondFrame),
    /// Precomputed Solar Eclipse corona pose, diamond ring angle, stars, and drifting dust motes for this frame.
    SolarEclipse(SolarEclipseFrame),
    /// Precomputed Neon Skyline parallax offsets, traffic streaks, and slanted rain for this frame.
    NeonSkyline(NeonSkylineFrame),
    /// Precomputed Campfire Night flicker intensity, stars, rising embers, and fireflies for this frame.
    CampfireNight(CampfireNightFrame),
    /// Precomputed Conway's Game of Life toroidal bit-grid and cell age planes for this frame.
    GameOfLife(GameOfLifeFrame),
    /// Precomputed Boids steering flock positions and soft trails for this frame.
    BoidsFlock(BoidsFlockFrame),
    /// Precomputed Falling Sand grain grid and pour nozzles for this frame.
    Sandpile(SandpileFrame),
    /// Precomputed Wave Tank raindrop impulses and reflections for this frame.
    WaveTank(WaveTankFrame),
    /// Precomputed Gray-Scott Reaction-Diffusion activator field for this frame.
    ReactionDiffusion(ReactionDiffusionFrame),
    /// Precomputed Ant Colony pheromone grid and foraging ant positions for this frame.
    AntColony(AntColonyFrame),
    /// Precomputed Gravity Orbits N-body positions and orbital trails for this frame.
    GravityOrbits(GravityOrbitsFrame),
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
            AmbientPreset::AssemblyLine => {
                Self::AssemblyLine(AssemblyLineFrame::new(phase_ms, aspect))
            }
            AmbientPreset::CorridorCrawl => {
                Self::CorridorCrawl(CorridorCrawlFrame::new(phase_ms, aspect))
            }
            AmbientPreset::TorchlitDungeon => {
                Self::TorchlitDungeon(TorchlitDungeonFrame::new(phase_ms, aspect))
            }
            AmbientPreset::RainOnGlass => {
                Self::RainOnGlass(RainOnGlassFrame::new(phase_ms, aspect))
            }
            AmbientPreset::KoiPond => Self::KoiPond(KoiPondFrame::new(phase_ms, aspect)),
            AmbientPreset::SolarEclipse => {
                Self::SolarEclipse(SolarEclipseFrame::new(phase_ms, aspect))
            }
            AmbientPreset::NeonSkyline => {
                Self::NeonSkyline(NeonSkylineFrame::new(phase_ms, aspect))
            }
            AmbientPreset::CampfireNight => {
                Self::CampfireNight(CampfireNightFrame::new(phase_ms, aspect))
            }
            AmbientPreset::GameOfLife => Self::GameOfLife(GameOfLifeFrame::new(phase_ms)),
            AmbientPreset::BoidsFlock => Self::BoidsFlock(BoidsFlockFrame::new(phase_ms, aspect)),
            AmbientPreset::Sandpile => Self::Sandpile(SandpileFrame::new(phase_ms)),
            AmbientPreset::WaveTank => Self::WaveTank(WaveTankFrame::new(phase_ms, aspect)),
            AmbientPreset::ReactionDiffusion => {
                Self::ReactionDiffusion(ReactionDiffusionFrame::new(phase_ms))
            }
            AmbientPreset::AntColony => Self::AntColony(AntColonyFrame::new(phase_ms)),
            AmbientPreset::GravityOrbits => {
                Self::GravityOrbits(GravityOrbitsFrame::new(phase_ms, aspect))
            }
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
            Self::AssemblyLine(ref frame) => render_assembly_line_pixel(u * frame.aspect, v, frame),
            Self::CorridorCrawl(ref frame) => render_corridor_crawl_pixel(u, v, frame),
            Self::TorchlitDungeon(ref frame) => render_torchlit_dungeon_pixel(u, v, frame),
            Self::RainOnGlass(ref frame) => render_rain_on_glass_pixel(u, v, frame),
            Self::KoiPond(ref frame) => render_koi_pond_pixel(u, v, frame),
            Self::SolarEclipse(ref frame) => render_solar_eclipse_pixel(u, v, frame),
            Self::NeonSkyline(ref frame) => render_neon_skyline_pixel(u, v, frame),
            Self::CampfireNight(ref frame) => render_campfire_night_pixel(u, v, frame),
            Self::GameOfLife(ref frame) => shade_game_of_life_pixel(u, v, frame),
            Self::BoidsFlock(ref frame) => shade_boids_flock_pixel(u * frame.aspect, v, frame),
            Self::Sandpile(ref frame) => shade_sandpile_pixel(u, v, frame),
            Self::WaveTank(ref frame) => shade_wave_tank_pixel(u * frame.aspect, v, frame),
            Self::ReactionDiffusion(ref frame) => shade_reaction_diffusion_pixel(u, v, frame),
            Self::AntColony(ref frame) => shade_ant_colony_pixel(u, v, frame),
            Self::GravityOrbits(ref frame) => shade_gravity_orbits_pixel(u * frame.aspect, v, frame),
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

/// Static trajectory specification for one deterministic welding spark particle in Assembly Line.
#[derive(Clone, Copy)]
struct AssemblySparkSpec {
    /// Initial horizontal launch velocity in aspect-scaled units per second.
    vx: f32,
    /// Initial vertical launch velocity in normalized vertical units per second (negative rises upward).
    vy: f32,
    /// Spark lifecycle repetition rate in cycles per second.
    rate: f32,
    /// Initial cycle phase offset in `[0.0, 1.0)`.
    phase: f32,
    /// Relative spark core radius multiplier.
    size: f32,
}

/// Ten staggered gravity-arc spark trajectories fanning wide outward from the Assembly Line arc welder.
const ASSEMBLY_SPARK_SPECS: [AssemblySparkSpec; ASSEMBLY_SPARK_COUNT] = [
    AssemblySparkSpec {
        vx: -1.12,
        vy: -0.58,
        rate: 1.38,
        phase: 0.06,
        size: 1.25,
    },
    AssemblySparkSpec {
        vx: -0.82,
        vy: -0.72,
        rate: 1.54,
        phase: 0.20,
        size: 1.15,
    },
    AssemblySparkSpec {
        vx: -0.46,
        vy: -0.64,
        rate: 1.32,
        phase: 0.34,
        size: 1.05,
    },
    AssemblySparkSpec {
        vx: 0.42,
        vy: -0.68,
        rate: 1.48,
        phase: 0.14,
        size: 1.15,
    },
    AssemblySparkSpec {
        vx: 0.78,
        vy: -0.62,
        rate: 1.36,
        phase: 0.28,
        size: 1.25,
    },
    AssemblySparkSpec {
        vx: 1.14,
        vy: -0.50,
        rate: 1.52,
        phase: 0.44,
        size: 1.10,
    },
    AssemblySparkSpec {
        vx: -0.96,
        vy: -0.36,
        rate: 1.64,
        phase: 0.58,
        size: 1.05,
    },
    AssemblySparkSpec {
        vx: -0.28,
        vy: -0.52,
        rate: 1.44,
        phase: 0.71,
        size: 1.20,
    },
    AssemblySparkSpec {
        vx: 0.58,
        vy: -0.42,
        rate: 1.60,
        phase: 0.80,
        size: 1.10,
    },
    AssemblySparkSpec {
        vx: 0.98,
        vy: -0.32,
        rate: 1.34,
        phase: 0.90,
        size: 1.15,
    },
];

/// Precomputed per-frame state for one metallic workpiece riding the Assembly Line conveyor belt.
#[derive(Clone, Copy)]
struct AssemblyWorkpiece {
    /// Horizontal center in aspect-scaled bar space.
    cx: f32,
    /// Top vertical coordinate on the belt (compresses slightly after passing the hydraulic stamper).
    top_v: f32,
    /// Smooth stamping completion factor in `[0.0, 1.0]`.
    stamp_t: f32,
    /// Smooth welding completion factor in `[0.0, 1.0]`.
    weld_t: f32,
    /// Residual hot-seam incandescent glow right after exiting the arc welder.
    hot_seam: f32,
    /// Smooth QC-scanner verification completion factor in `[0.0, 1.0]`.
    qc_t: f32,
}

/// Precomputed per-frame state for one flying welding spark streak in Assembly Line.
#[derive(Clone, Copy)]
struct AssemblySpark {
    /// Leading spark head X coordinate in aspect-scaled space.
    x: f32,
    /// Leading spark head Y coordinate in `[0.0, 1.0]`.
    y: f32,
    /// Short trailing spark tail X coordinate in aspect-scaled space.
    tail_x: f32,
    /// Short trailing spark tail Y coordinate in `[0.0, 1.0]`.
    tail_y: f32,
    /// Color temperature scalar (`1.0` white-cyan near arc, `0.0` deep orange ember).
    heat: f32,
    /// Visibility alpha in `[0.0, 1.0]` combining arc engagement and spark age envelope.
    alpha: f32,
    /// Effective spark streak thickness in aspect-scaled units.
    radius: f32,
}

/// Precomputed per-frame state for one upper-beam status beacon LED in Assembly Line.
#[derive(Clone, Copy)]
struct AssemblyBeacon {
    /// Horizontal center in aspect-scaled bar space.
    cx: f32,
    /// Pulsing luminance scalar in `[0.0, 1.0]`.
    brightness: f32,
    /// Emissive RGB color (alternating emerald green and industrial amber).
    rgb: (f32, f32, f32),
}

/// Precomputed stack-only scene snapshot for one Assembly Line frame.
#[derive(Clone, Copy)]
struct AssemblyLineFrame {
    /// Frame width-to-height aspect ratio (`width / height`).
    aspect: f32,
    /// Cumulative conveyor belt linear travel offset in aspect-scaled units.
    belt_offset_sx: f32,
    /// Cosine of the rotating under-belt roller angle for spoke specular shading.
    roller_cos: f32,
    /// Sine of the rotating under-belt roller angle for spoke specular shading.
    roller_sin: f32,
    /// Horizontal positions of the 4 warm overhead pendant lamps in aspect-scaled space.
    lamp_x: [f32; ASSEMBLY_LAMP_COUNT],
    /// Pulsing status indicator beacons along the upper steel gantry beam.
    beacons: [AssemblyBeacon; ASSEMBLY_BEACON_COUNT],
    /// Horizontal center of the gliding overhead gantry crane trolley.
    trolley_x: f32,
    /// Horizontal center of Station 1 (Hydraulic Stamper / Press).
    press_x: f32,
    /// Bottom vertical coordinate of the hydraulic press anvil plate.
    press_bottom_v: f32,
    /// Hydraulic press engagement factor in `[0.0, 1.0]` (`1.0` at full stamp contact).
    press_engage: f32,
    /// Horizontal center of Station 2 (Robotic Arc Welder).
    weld_x: f32,
    /// Robotic welder shoulder pivot `(x, y)`.
    weld_shoulder: (f32, f32),
    /// Robotic welder articulated elbow joint `(x, y)`.
    weld_elbow: (f32, f32),
    /// Robotic welder torch tip `(x, y)`.
    weld_tip: (f32, f32),
    /// Electric welding arc flash intensity in `[0.0, 1.0]`.
    arc_intensity: f32,
    /// Subtle high-frequency arc shimmer modulation in `[0.85, 1.15]`.
    arc_flicker: f32,
    /// Deterministic welding spark particles active on this frame.
    sparks: [AssemblySpark; ASSEMBLY_SPARK_COUNT],
    /// Horizontal center of Station 3 (QC Laser Scanner Gate).
    scan_x: f32,
    /// Instantaneous horizontal coordinate of the sweeping emerald laser beam.
    scan_beam_x: f32,
    /// Vertical stop coordinate where the QC laser beam terminates (workpiece top or belt top).
    scan_hit_v: f32,
    /// QC scanner active detection intensity in `[0.0, 1.0]`.
    scan_engage: f32,
    /// Five metallic workpieces riding left-to-right along the conveyor belt.
    workpieces: [AssemblyWorkpiece; ASSEMBLY_WORKPIECE_COUNT],
}

impl AssemblyLineFrame {
    /// Precomputes all Assembly Line stations, workpieces, crane motion, and welding sparks for `phase_ms`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * MS_TO_SECS;
        let belt_offset_sx = secs * ASSEMBLY_BELT_U_SPEED * aspect;
        let roller_angle = belt_offset_sx / ASSEMBLY_ROLLER_RADIUS;
        let roller_cos = fast_cos(roller_angle);
        let roller_sin = fast_sin(roller_angle);

        let press_x = ASSEMBLY_PRESS_U * aspect;
        let weld_x = ASSEMBLY_WELD_U * aspect;
        let scan_x = ASSEMBLY_SCAN_U * aspect;

        let mut lamp_x = [0.0f32; ASSEMBLY_LAMP_COUNT];
        for (slot, &anchor_u) in lamp_x.iter_mut().zip(ASSEMBLY_LAMP_ANCHORS.iter()) {
            *slot = anchor_u * aspect;
        }

        let mut beacons = [AssemblyBeacon {
            cx: 0.0,
            brightness: 0.6,
            rgb: (0.18, 0.96, 0.50),
        }; ASSEMBLY_BEACON_COUNT];
        for (idx, (slot, &anchor_u)) in beacons
            .iter_mut()
            .zip(ASSEMBLY_BEACON_ANCHORS.iter())
            .enumerate()
        {
            let is_green = idx.is_multiple_of(2);
            let pulse =
                0.58 + 0.42 * fast_sin(secs * (1.35 + (idx as f32) * 0.18) + (idx as f32) * 1.4);
            *slot = AssemblyBeacon {
                cx: anchor_u * aspect,
                brightness: pulse,
                rgb: if is_green {
                    (0.18, 0.98, 0.52)
                } else {
                    (1.00, 0.68, 0.14)
                },
            };
        }

        let trolley_u = 0.50 + 0.36 * fast_sin(secs * 0.24 - 0.55);
        let trolley_x = trolley_u * aspect;

        let mut workpieces = [AssemblyWorkpiece {
            cx: 0.0,
            top_v: 0.52,
            stamp_t: 0.0,
            weld_t: 0.0,
            hot_seam: 0.0,
            qc_t: 0.0,
        }; ASSEMBLY_WORKPIECE_COUNT];

        let u_spacing = ASSEMBLY_WORKPIECE_U_SPAN / (ASSEMBLY_WORKPIECE_COUNT as f32);
        let mut nearest_press_dx = f32::MAX;
        let mut nearest_weld_dx = f32::MAX;
        let mut nearest_scan_dx = f32::MAX;
        let mut scan_hit_v = ASSEMBLY_BELT_TOP_V;

        for (idx, slot) in workpieces.iter_mut().enumerate() {
            let raw_u = (idx as f32) * u_spacing
                + secs * ASSEMBLY_BELT_U_SPEED
                + ASSEMBLY_WORKPIECE_U_OFFSET;
            let u = wrap_positive(raw_u, ASSEMBLY_WORKPIECE_U_SPAN) + ASSEMBLY_WORKPIECE_U_MIN;
            let cx = u * aspect;

            let stamp_t = smoothstep(press_x - 0.06, press_x + 0.12, cx);
            let weld_t = smoothstep(weld_x - 0.06, weld_x + 0.16, cx);
            let qc_t = smoothstep(scan_x - 0.06, scan_x + 0.12, cx);
            let after_weld = cx - weld_x;
            let hot_seam = if after_weld > -0.14 && after_weld < 0.72 {
                smoothstep(-0.14, 0.02, after_weld) * (1.0 - smoothstep(0.08, 0.72, after_weld))
            } else {
                0.0
            };
            let height = 0.240 - 0.032 * stamp_t;
            let top_v = ASSEMBLY_BELT_TOP_V - height;

            nearest_press_dx = nearest_press_dx.min((cx - press_x).abs());
            nearest_weld_dx = nearest_weld_dx.min((cx - weld_x).abs());
            let scan_dx = (cx - scan_x).abs();
            if scan_dx < nearest_scan_dx {
                nearest_scan_dx = scan_dx;
            }
            *slot = AssemblyWorkpiece {
                cx,
                top_v,
                stamp_t,
                weld_t,
                hot_seam,
                qc_t,
            };
        }

        let press_raw = 1.0 - smoothstep(0.06, 0.44, nearest_press_dx);
        let press_engage = press_raw * press_raw;
        let press_bottom_v = 0.31 + 0.195 * press_engage;

        let weld_engage = 1.0 - smoothstep(0.08, 0.48, nearest_weld_dx);
        let weld_shoulder = (weld_x - 0.12, 0.18);
        let weld_elbow = (
            weld_x - 0.27 + 0.07 * weld_engage,
            0.30 + 0.06 * weld_engage,
        );
        let weld_tip = (
            weld_x + 0.045 * fast_sin(secs * 5.2) * weld_engage,
            0.33 + 0.175 * weld_engage,
        );
        let arc_intensity = smoothstep(0.28, 0.72, weld_engage);
        let arc_flicker = 0.92 + 0.14 * fast_sin(secs * 19.0);

        let mut sparks = [AssemblySpark {
            x: -2.0,
            y: -2.0,
            tail_x: -2.0,
            tail_y: -2.0,
            heat: 0.0,
            alpha: 0.0,
            radius: 0.03,
        }; ASSEMBLY_SPARK_COUNT];

        if arc_intensity > 0.01 {
            let gravity = 1.18;
            let tail_dt = 0.085;
            for (slot, spec) in sparks.iter_mut().zip(ASSEMBLY_SPARK_SPECS.iter()) {
                let age = wrap_positive(secs * spec.rate + spec.phase, 1.0);
                let prev_age = (age - tail_dt).max(0.0);
                let x = weld_tip.0 + spec.vx * age;
                let y = weld_tip.1 + spec.vy * age + 0.5 * gravity * age * age;
                let tail_x = weld_tip.0 + spec.vx * prev_age;
                let tail_y = weld_tip.1 + spec.vy * prev_age + 0.5 * gravity * prev_age * prev_age;
                let env = smoothstep(0.0, 0.08, age) * (1.0 - smoothstep(0.62, 1.0, age));
                let heat = (1.0 - smoothstep(0.06, 0.52, age)).clamp(0.0, 1.0);
                *slot = AssemblySpark {
                    x,
                    y,
                    tail_x,
                    tail_y,
                    heat,
                    alpha: env * arc_intensity,
                    radius: 0.038 * spec.size,
                };
            }
        }

        let scan_beam_x = scan_x + 0.14 * fast_sin(secs * 2.8);
        let scan_engage = 1.0 - smoothstep(0.08, 0.44, nearest_scan_dx);
        for piece in &workpieces {
            if (scan_beam_x - piece.cx).abs() <= ASSEMBLY_WORKPIECE_HALF_W {
                scan_hit_v = piece.top_v;
            }
        }

        Self {
            aspect,
            belt_offset_sx,
            roller_cos,
            roller_sin,
            lamp_x,
            beacons,
            trolley_x,
            press_x,
            press_bottom_v,
            press_engage,
            weld_x,
            weld_shoulder,
            weld_elbow,
            weld_tip,
            arc_intensity,
            arc_flicker,
            sparks,
            scan_x,
            scan_beam_x,
            scan_hit_v,
            scan_engage,
            workpieces,
        }
    }
}

/// Computes Euclidean distance from point `(px, py)` to line segment `(ax, ay)-(bx, by)`.
#[inline]
fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let ab_len2 = abx * abx + aby * aby;
    if ab_len2 <= 1e-6 {
        let dx = px - ax;
        let dy = py - ay;
        return (dx * dx + dy * dy).sqrt();
    }
    let t = (((px - ax) * abx + (py - ay) * aby) / ab_len2).clamp(0.0, 1.0);
    let dx = px - (ax + abx * t);
    let dy = py - (ay + aby * t);
    (dx * dx + dy * dy).sqrt()
}

/// Evaluates the Assembly Line factory wall, girders, warm overhead light cones, upper beam, conveyor belt, and rotating rollers at `(sx, v)`.
#[inline]
fn render_assembly_line_backdrop(sx: f32, v: f32, frame: &AssemblyLineFrame) -> (f32, f32, f32) {
    let u = if frame.aspect > f32::EPSILON {
        sx / frame.aspect
    } else {
        0.5
    };

    if v < 0.115 {
        let beam_shade = 0.85 + 0.15 * (1.0 - smoothstep(0.0, 0.08, v));
        let mut rgb = (0.14 * beam_shade, 0.16 * beam_shade, 0.20 * beam_shade);
        let rivet = wrap_positive(sx, 0.45);
        if (rivet - 0.225).abs() < 0.045 && (v - 0.055).abs() < 0.024 {
            rgb = lerp_rgb(rgb, (0.24, 0.27, 0.33), 0.65);
        }
        let lower_lip = smoothstep(0.092, 0.112, v);
        rgb = lerp_rgb(rgb, (0.28, 0.32, 0.39), lower_lip * 0.85);
        return rgb;
    }

    if v < ASSEMBLY_BELT_TOP_V {
        let wall_t = ((v - 0.115) / (ASSEMBLY_BELT_TOP_V - 0.115)).clamp(0.0, 1.0);
        let mut rgb = lerp_rgb((0.062, 0.072, 0.092), (0.102, 0.110, 0.128), wall_t);
        if wall_t > 0.65 {
            rgb = lerp_rgb(rgb, (0.068, 0.074, 0.088), smoothstep(0.65, 1.0, wall_t));
        }

        let bay_phase = wrap_positive(u * 6.0, 1.0);
        let pillar_dist = bay_phase.min(1.0 - bay_phase);
        if pillar_dist < 0.075 {
            let pillar_mask = 1.0 - smoothstep(0.04, 0.075, pillar_dist);
            let edge = smoothstep(0.03, 0.058, pillar_dist)
                * (1.0 - smoothstep(0.058, 0.075, pillar_dist));
            let pillar_rgb = lerp_rgb((0.055, 0.064, 0.082), (0.16, 0.18, 0.22), edge * 0.9);
            rgb = lerp_rgb(rgb, pillar_rgb, pillar_mask * 0.88);
        } else if (0.17..0.46).contains(&v) && pillar_dist > 0.14 {
            let win_x = smoothstep(0.14, 0.18, pillar_dist);
            let win_y = smoothstep(0.17, 0.21, v) * (1.0 - smoothstep(0.42, 0.46, v));
            let mullion = 1.0 - smoothstep(0.015, 0.032, (v - 0.315).abs());
            let glass = lerp_rgb(
                (0.11, 0.16, 0.23),
                (0.15, 0.21, 0.29),
                1.0 - (v - 0.17) / 0.29,
            );
            let pane_rgb = lerp_rgb(glass, (0.06, 0.07, 0.09), mullion * 0.8);
            rgb = lerp_rgb(rgb, pane_rgb, win_x * win_y * 0.65);
        }

        for &lx in &frame.lamp_x {
            let dx = (sx - lx).abs();
            let depth = v - 0.13;
            if depth > 0.0 {
                let cone_w = 0.18 + depth * 1.15;
                if dx < cone_w {
                    let radial = 1.0 - smoothstep(0.0, cone_w, dx);
                    let falloff = (1.0 - smoothstep(0.0, 0.62, depth)) * (0.48 + 0.52 * radial);
                    rgb = add_rgb(rgb, (0.42, 0.28, 0.12), radial * falloff * 0.68);
                }
            }
            if dx < 0.16 && v < 0.19 {
                let hood_mask =
                    (1.0 - smoothstep(0.09, 0.15, dx)) * (1.0 - smoothstep(0.13, 0.165, v));
                rgb = lerp_rgb(rgb, (0.18, 0.20, 0.24), hood_mask);
                let bulb_d2 = dx * dx + (v - 0.158) * (v - 0.158);
                if bulb_d2 < 0.009 {
                    let bulb = 1.0 / (1.0 + 360.0 * bulb_d2);
                    rgb = add_rgb(rgb, (1.00, 0.86, 0.54), bulb * 0.95);
                }
            }
        }

        return rgb;
    }

    if v < ASSEMBLY_BELT_BOTTOM_V {
        let belt_t = (v - ASSEMBLY_BELT_TOP_V) / (ASSEMBLY_BELT_BOTTOM_V - ASSEMBLY_BELT_TOP_V);
        let mut rgb = lerp_rgb((0.12, 0.135, 0.16), (0.075, 0.085, 0.105), belt_t);
        let top_sheen = 1.0 - smoothstep(0.0, 0.22, belt_t);
        rgb = add_rgb(rgb, (0.10, 0.12, 0.15), top_sheen * 0.7);

        let tread_x = wrap_positive(
            (sx - frame.belt_offset_sx) + (v - ASSEMBLY_BELT_TOP_V) * 0.45,
            ASSEMBLY_TREAD_PITCH,
        );
        let tread_dist = (tread_x - ASSEMBLY_TREAD_PITCH * 0.5).abs();
        let tread_mask = 1.0 - smoothstep(0.032, 0.068, tread_dist);
        rgb = lerp_rgb(rgb, (0.25, 0.29, 0.35), tread_mask * 0.85);
        return rgb;
    }

    if v < ASSEMBLY_RAIL_BOTTOM_V {
        let rail_t =
            (v - ASSEMBLY_BELT_BOTTOM_V) / (ASSEMBLY_RAIL_BOTTOM_V - ASSEMBLY_BELT_BOTTOM_V);
        let mut rgb = lerp_rgb(
            (0.40, 0.45, 0.52),
            (0.15, 0.18, 0.22),
            smoothstep(0.0, 0.45, rail_t),
        );
        if rail_t > 0.35 {
            let hazard = wrap_positive(sx * 1.15 + v * 1.8, 0.60);
            let stripe = smoothstep(0.08, 0.14, hazard) * (1.0 - smoothstep(0.26, 0.32, hazard));
            rgb = lerp_rgb(rgb, (0.78, 0.56, 0.12), stripe * 0.55);
        }
        return rgb;
    }

    let mut rgb = (0.035, 0.042, 0.055);
    let cell = (sx / ASSEMBLY_ROLLER_PITCH).floor();
    let roller_cx = (cell + 0.5) * ASSEMBLY_ROLLER_PITCH;
    let dx = sx - roller_cx;
    let dy = v - ASSEMBLY_ROLLER_CENTER_V;
    let d2 = dx * dx + dy * dy;
    let outer = ASSEMBLY_ROLLER_RADIUS * 1.18;
    if d2 < outer * outer {
        let dist = d2.sqrt();
        let mask = 1.0 - smoothstep(ASSEMBLY_ROLLER_RADIUS * 0.78, outer, dist);
        let rim = smoothstep(
            ASSEMBLY_ROLLER_RADIUS * 0.42,
            ASSEMBLY_ROLLER_RADIUS * 0.78,
            dist,
        );
        let spoke_dot = (dx * frame.roller_cos + dy * frame.roller_sin) / ASSEMBLY_ROLLER_RADIUS;
        let spoke_bar = 1.0 - smoothstep(0.18, 0.42, spoke_dot.abs());
        let brass_rim = (0.64, 0.53, 0.32);
        let steel_hub = (0.26, 0.30, 0.37);
        let mut roller_rgb = lerp_rgb(steel_hub, brass_rim, rim * 0.85);
        roller_rgb = lerp_rgb(
            roller_rgb,
            (0.88, 0.78, 0.56),
            spoke_bar * (1.0 - rim * 0.45) * 0.70,
        );
        rgb = lerp_rgb(rgb, roller_rgb, mask);
    }
    rgb
}

/// Blends the gliding overhead gantry crane trolley onto `rgb` at `(sx, v)`.
#[inline]
fn blend_assembly_trolley(
    mut rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    frame: &AssemblyLineFrame,
) -> (f32, f32, f32) {
    let dx = sx - frame.trolley_x;
    if dx.abs() > 0.28 || v > 0.30 {
        return rgb;
    }
    if (0.065..0.185).contains(&v) && dx.abs() < 0.21 {
        let bx = 1.0 - smoothstep(0.16, 0.21, dx.abs());
        let by = smoothstep(0.065, 0.09, v) * (1.0 - smoothstep(0.155, 0.185, v));
        let top_hi = 1.0 - smoothstep(0.075, 0.12, v);
        let body_rgb = lerp_rgb((0.86, 0.58, 0.12), (0.98, 0.78, 0.26), top_hi * 0.65);
        rgb = lerp_rgb(rgb, body_rgb, bx * by * 0.95);
        if v > 0.135 && dx.abs() < 0.15 {
            rgb = lerp_rgb(rgb, (0.20, 0.23, 0.28), bx * by * 0.65);
        }
    }
    if (0.175..0.265).contains(&v) && dx.abs() < 0.05 {
        let cable = 1.0 - smoothstep(0.018, 0.042, dx.abs());
        rgb = lerp_rgb(rgb, (0.56, 0.62, 0.70), cable * 0.85);
    }
    let lamp_d2 = dx * dx + (v - 0.088) * (v - 0.088);
    if lamp_d2 < 0.005 {
        let glow = 1.0 / (1.0 + 480.0 * lamp_d2);
        rgb = add_rgb(rgb, (1.00, 0.76, 0.18), glow * 0.90);
    }
    rgb
}

/// Blends one transforming metallic workpiece riding the conveyor onto `rgb` at `(sx, v)`.
#[inline]
fn blend_assembly_workpiece(
    mut rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    piece: &AssemblyWorkpiece,
) -> (f32, f32, f32) {
    let dx = sx - piece.cx;
    if dx.abs() > ASSEMBLY_WORKPIECE_HALF_W + 0.05
        || v < piece.top_v - 0.04
        || v > ASSEMBLY_BELT_TOP_V + 0.04
    {
        return rgb;
    }

    let mask_x = 1.0
        - smoothstep(
            ASSEMBLY_WORKPIECE_HALF_W - 0.03,
            ASSEMBLY_WORKPIECE_HALF_W + 0.025,
            dx.abs(),
        );
    let mask_y = smoothstep(piece.top_v - 0.02, piece.top_v + 0.025, v)
        * (1.0 - smoothstep(ASSEMBLY_BELT_TOP_V - 0.01, ASSEMBLY_BELT_TOP_V + 0.025, v));
    let mask = mask_x * mask_y;
    if mask <= 0.005 {
        return rgb;
    }

    let local_y = ((v - piece.top_v) / (ASSEMBLY_BELT_TOP_V - piece.top_v)).clamp(0.0, 1.0);
    let raw_rgb = (0.58, 0.64, 0.72);
    let stamped_rgb = (0.48, 0.55, 0.64);
    let finished_rgb = (0.14, 0.62, 0.78);

    let mut body = lerp_rgb(raw_rgb, stamped_rgb, piece.stamp_t);
    body = lerp_rgb(body, finished_rgb, piece.weld_t);

    let shade = 0.76 + 0.34 * (1.0 - local_y);
    body = (body.0 * shade, body.1 * shade, body.2 * shade);

    if local_y < 0.24 {
        let bevel = 1.0 - smoothstep(0.0, 0.24, local_y);
        body = lerp_rgb(body, (0.86, 0.92, 0.98), bevel * 0.50);
    }

    if piece.stamp_t > 0.05
        && (0.38..0.72).contains(&local_y)
        && dx.abs() < ASSEMBLY_WORKPIECE_HALF_W * 0.72
    {
        let band_rgb = lerp_rgb((0.86, 0.56, 0.18), (0.28, 0.94, 0.98), piece.weld_t);
        body = lerp_rgb(body, band_rgb, piece.stamp_t * 0.82);
    }

    if piece.hot_seam > 0.02 {
        let seam_d = (local_y - 0.25).abs() + dx.abs() * 0.5;
        let seam_glow = (1.0 - smoothstep(0.0, 0.38, seam_d)) * piece.hot_seam;
        body = add_rgb(body, (1.00, 0.62, 0.16), seam_glow * 0.95);
    }

    if piece.qc_t > 0.10 {
        let led_dx = dx - ASSEMBLY_WORKPIECE_HALF_W * 0.46;
        let led_dy = v - (piece.top_v + 0.06);
        let led_d2 = led_dx * led_dx + led_dy * led_dy;
        if led_d2 < 0.0045 {
            let led = (1.0 / (1.0 + 520.0 * led_d2)) * piece.qc_t;
            body = add_rgb(body, (0.22, 1.00, 0.58), led * 1.15);
        }
    }

    rgb = lerp_rgb(rgb, body, mask * 0.96);
    rgb
}

/// Blends Station 1 (Hydraulic Stamper / Press) gantry housing, chrome piston rod, and anvil onto `rgb`.
#[inline]
fn blend_assembly_press(
    mut rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    frame: &AssemblyLineFrame,
) -> (f32, f32, f32) {
    let dx = sx - frame.press_x;
    if dx.abs() > 0.34 || v > 0.62 {
        return rgb;
    }

    if (0.04..0.26).contains(&v) && dx.abs() < 0.30 {
        let hx = 1.0 - smoothstep(0.24, 0.30, dx.abs());
        let hy = smoothstep(0.04, 0.07, v) * (1.0 - smoothstep(0.22, 0.26, v));
        let mut housing = (0.19, 0.22, 0.28);
        if dx.abs() > 0.17 {
            housing = (0.86, 0.56, 0.12);
        }
        let bevel = 1.0 - smoothstep(0.06, 0.14, v);
        housing = lerp_rgb(housing, (0.36, 0.41, 0.49), bevel * 0.35);
        rgb = lerp_rgb(rgb, housing, hx * hy * 0.96);

        let led_d2 = dx * dx + (v - 0.15) * (v - 0.15);
        if led_d2 < 0.0045 {
            let led_rgb = lerp_rgb((0.96, 0.72, 0.14), (1.00, 0.28, 0.16), frame.press_engage);
            let glow = 1.0 / (1.0 + 480.0 * led_d2);
            rgb = add_rgb(rgb, led_rgb, glow * 0.95);
        }
    }

    let anvil_top_v = frame.press_bottom_v - 0.085;
    if v >= 0.23 && v <= anvil_top_v + 0.02 && dx.abs() < 0.09 {
        let rod_mask = 1.0 - smoothstep(0.052, 0.085, dx.abs());
        let sheen = 0.68 + 0.32 * (1.0 - smoothstep(0.0, 0.055, (dx + 0.015).abs()));
        let rod_rgb = (0.76 * sheen, 0.81 * sheen, 0.88 * sheen);
        rgb = lerp_rgb(rgb, rod_rgb, rod_mask * 0.95);
    }

    if v >= anvil_top_v - 0.02 && v <= frame.press_bottom_v + 0.025 && dx.abs() < 0.25 {
        let ax = 1.0 - smoothstep(0.19, 0.245, dx.abs());
        let ay = smoothstep(anvil_top_v - 0.02, anvil_top_v + 0.015, v)
            * (1.0
                - smoothstep(
                    frame.press_bottom_v - 0.015,
                    frame.press_bottom_v + 0.022,
                    v,
                ));
        let lower_band = smoothstep(frame.press_bottom_v - 0.04, frame.press_bottom_v, v);
        let anvil_rgb = lerp_rgb((0.28, 0.32, 0.39), (0.94, 0.68, 0.16), lower_band * 0.85);
        rgb = lerp_rgb(rgb, anvil_rgb, ax * ay * 0.96);
    }

    if frame.press_engage > 0.68 {
        let impact_d2 = dx * dx + (v - frame.press_bottom_v) * (v - frame.press_bottom_v);
        if impact_d2 < 0.045 {
            let impact_strength = smoothstep(0.68, 1.0, frame.press_engage);
            let glow = 1.0 / (1.0 + 130.0 * impact_d2);
            rgb = add_rgb(rgb, (1.00, 0.72, 0.26), glow * impact_strength * 0.75);
        }
    }

    rgb
}

/// Blends Station 2 (Robotic Arc Welder) overhead turret and articulated 2-link industrial arm onto `rgb`.
#[inline]
fn blend_assembly_welder_arm(
    mut rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    frame: &AssemblyLineFrame,
) -> (f32, f32, f32) {
    let dx = sx - frame.weld_x;
    if dx.abs() > 0.42 || v > 0.68 {
        return rgb;
    }

    if (0.04..0.22).contains(&v) && dx.abs() < 0.25 {
        let tx = 1.0 - smoothstep(0.19, 0.245, dx.abs());
        let ty = smoothstep(0.04, 0.07, v) * (1.0 - smoothstep(0.185, 0.22, v));
        let turret = lerp_rgb(
            (0.20, 0.23, 0.29),
            (0.92, 0.46, 0.10),
            smoothstep(0.14, 0.20, v) * 0.65,
        );
        rgb = lerp_rgb(rgb, turret, tx * ty * 0.95);
    }

    let upper_d = dist_to_segment(
        sx,
        v,
        frame.weld_shoulder.0,
        frame.weld_shoulder.1,
        frame.weld_elbow.0,
        frame.weld_elbow.1,
    );
    if upper_d < 0.068 {
        let mask = 1.0 - smoothstep(0.032, 0.066, upper_d);
        let core = 1.0 - smoothstep(0.0, 0.032, upper_d);
        let arm_rgb = lerp_rgb((0.86, 0.42, 0.08), (1.00, 0.68, 0.18), core * 0.55);
        rgb = lerp_rgb(rgb, arm_rgb, mask * 0.96);
    }

    let fore_d = dist_to_segment(
        sx,
        v,
        frame.weld_elbow.0,
        frame.weld_elbow.1,
        frame.weld_tip.0,
        frame.weld_tip.1,
    );
    if fore_d < 0.060 {
        let mask = 1.0 - smoothstep(0.028, 0.058, fore_d);
        let core = 1.0 - smoothstep(0.0, 0.028, fore_d);
        let fore_rgb = lerp_rgb((0.92, 0.50, 0.10), (1.00, 0.78, 0.24), core * 0.60);
        rgb = lerp_rgb(rgb, fore_rgb, mask * 0.96);
    }

    for &(jx, jy) in &[frame.weld_shoulder, frame.weld_elbow] {
        let jdx = sx - jx;
        let jdy = v - jy;
        let jd2 = jdx * jdx + jdy * jdy;
        if jd2 < 0.0042 {
            let jmask = 1.0 - smoothstep(0.038, 0.062, jd2.sqrt());
            rgb = lerp_rgb(rgb, (0.22, 0.26, 0.33), jmask * 0.95);
        }
    }

    let tip_dx = sx - frame.weld_tip.0;
    let tip_dy = v - frame.weld_tip.1;
    let tip_d2 = tip_dx * tip_dx + tip_dy * tip_dy;
    if tip_d2 < 0.0030 {
        let tip_mask = 1.0 - smoothstep(0.028, 0.052, tip_d2.sqrt());
        rgb = lerp_rgb(rgb, (0.34, 0.39, 0.46), tip_mask * 0.95);
    }

    rgb
}

/// Blends Station 3 (QC Laser Scanner Gate) arch housing and sweeping emerald/cyan vertical scan beam onto `rgb`.
#[inline]
fn blend_assembly_scanner(
    mut rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    frame: &AssemblyLineFrame,
) -> (f32, f32, f32) {
    let dx = sx - frame.scan_x;
    if dx.abs() > 0.44 || v > 0.78 {
        return rgb;
    }

    if (0.04..0.24).contains(&v) && dx.abs() < 0.28 {
        let ax = 1.0 - smoothstep(0.22, 0.28, dx.abs());
        let ay = smoothstep(0.04, 0.07, v) * (1.0 - smoothstep(0.205, 0.24, v));
        let mut arch_rgb = (0.16, 0.20, 0.26);
        if v > 0.175 {
            arch_rgb = (0.10, 0.42, 0.46);
        }
        rgb = lerp_rgb(rgb, arch_rgb, ax * ay * 0.96);

        let led_d2 = dx * dx + (v - 0.125) * (v - 0.125);
        if led_d2 < 0.0055 {
            let led_rgb = lerp_rgb((0.14, 0.65, 0.74), (0.20, 1.00, 0.56), frame.scan_engage);
            let glow = 1.0 / (1.0 + 420.0 * led_d2);
            rgb = add_rgb(rgb, led_rgb, glow * (0.75 + 0.55 * frame.scan_engage));
        }
    }

    if v >= 0.22 && v <= frame.scan_hit_v + 0.05 {
        let beam_dx = (sx - frame.scan_beam_x).abs();
        let beam_boost = 0.62 + 0.72 * frame.scan_engage;
        let cone_w = 0.09 + (v - 0.22) * 0.32;
        if beam_dx < cone_w {
            let fan = 1.0 - smoothstep(0.0, cone_w, beam_dx);
            rgb = add_rgb(rgb, (0.06, 0.62, 0.52), fan * fan * 0.44 * beam_boost);
        }
        if beam_dx < 0.08 {
            let core = 1.0 - smoothstep(0.012, 0.072, beam_dx);
            rgb = add_rgb(rgb, (0.28, 1.00, 0.80), core * 0.88 * beam_boost);
        }
        let hit_dy = v - frame.scan_hit_v;
        let hit_d2 = beam_dx * beam_dx + hit_dy * hit_dy;
        if hit_d2 < 0.018 {
            let hit_glow = 1.0 / (1.0 + 220.0 * hit_d2);
            rgb = add_rgb(rgb, (0.45, 1.00, 0.85), hit_glow * 0.95 * beam_boost);
        }
    }

    rgb
}

/// Blends the robotic welder's blazing cyan-white and amber electric arc flash onto `rgb`.
#[inline]
fn blend_assembly_weld_arc(
    mut rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    frame: &AssemblyLineFrame,
) -> (f32, f32, f32) {
    let adx = sx - frame.weld_tip.0;
    let ady = v - frame.weld_tip.1;
    let ad2 = adx * adx + ady * ady;
    if ad2 < 0.36 {
        let edge_fade = 1.0 - smoothstep(0.08, 0.36, ad2);
        let core_glow = (1.0 / (1.0 + 210.0 * ad2)) * edge_fade;
        let halo_glow = (1.0 / (1.0 + 24.0 * ad2)) * edge_fade;
        let strength = frame.arc_intensity * frame.arc_flicker;
        rgb = add_rgb(rgb, (0.34, 0.86, 1.00), halo_glow * 0.48 * strength);
        rgb = add_rgb(rgb, (0.96, 1.00, 1.00), core_glow * 1.30 * strength);
        rgb = add_rgb(rgb, (1.00, 0.64, 0.16), halo_glow * 0.38 * strength);
    }
    rgb
}

/// Blends the robotic welder's blazing cyan-white electric arc flash and gravity-arc spark bursts onto `rgb`.
#[inline]
fn blend_assembly_weld_arc_and_sparks(
    mut rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    frame: &AssemblyLineFrame,
) -> (f32, f32, f32) {
    if frame.arc_intensity <= 0.01 {
        return rgb;
    }

    rgb = blend_assembly_weld_arc(rgb, sx, v, frame);

    for spark in &frame.sparks {
        rgb = blend_assembly_spark(rgb, sx, v, spark);
    }

    rgb
}

/// Blends one gravity-arc welding spark streak onto `rgb` at `(sx, v)`.
#[inline]
fn blend_assembly_spark(
    rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    spark: &AssemblySpark,
) -> (f32, f32, f32) {
    if spark.alpha <= 0.01 {
        return rgb;
    }
    let min_x = spark.x.min(spark.tail_x) - spark.radius * 2.2;
    let max_x = spark.x.max(spark.tail_x) + spark.radius * 2.2;
    let min_y = spark.y.min(spark.tail_y) - spark.radius * 2.2;
    let max_y = spark.y.max(spark.tail_y) + spark.radius * 2.2;
    if sx < min_x || sx > max_x || v < min_y || v > max_y {
        return rgb;
    }
    let dist = dist_to_segment(sx, v, spark.tail_x, spark.tail_y, spark.x, spark.y);
    let cutoff = spark.radius * 2.2;
    if dist >= cutoff {
        return rgb;
    }
    let norm = dist / spark.radius;
    let edge_fade = 1.0 - smoothstep(1.2, 2.2, norm);
    let glow = (1.0 / (1.0 + 2.6 * norm * norm)) * edge_fade;
    let core = 1.0 - smoothstep(0.0, 1.15, norm);
    let color = lerp_rgb((1.00, 0.58, 0.08), (0.94, 0.99, 1.00), spark.heat);
    add_rgb(rgb, color, (0.72 * glow + 1.05 * core) * spark.alpha)
}

/// Blends one pulsing upper-beam status beacon LED onto `rgb` at `(sx, v)`.
#[inline]
fn blend_assembly_beacon(
    rgb: (f32, f32, f32),
    sx: f32,
    v: f32,
    beacon: &AssemblyBeacon,
) -> (f32, f32, f32) {
    let dx = sx - beacon.cx;
    let dy = v - 0.055;
    let d2 = dx * dx + dy * dy;
    if d2 >= 0.012 {
        return rgb;
    }
    let glow = 1.0 / (1.0 + 320.0 * d2);
    let core = 1.0 - smoothstep(0.0, 0.0022, d2);
    add_rgb(
        rgb,
        beacon.rgb,
        (0.62 * glow + 0.72 * core) * beacon.brightness,
    )
}

/// Assembly Line: industrial factory workshop backdrop, scrolling conveyor with rotating rollers, transforming workpieces, hydraulic press, robotic arc welder sparks, and QC laser scanner.
fn render_assembly_line_pixel(sx: f32, v: f32, frame: &AssemblyLineFrame) -> (f32, f32, f32) {
    let mut rgb = render_assembly_line_backdrop(sx, v, frame);
    rgb = blend_assembly_trolley(rgb, sx, v, frame);
    for piece in &frame.workpieces {
        rgb = blend_assembly_workpiece(rgb, sx, v, piece);
    }
    rgb = blend_assembly_press(rgb, sx, v, frame);
    rgb = blend_assembly_welder_arm(rgb, sx, v, frame);
    rgb = blend_assembly_scanner(rgb, sx, v, frame);
    rgb = blend_assembly_weld_arc_and_sparks(rgb, sx, v, frame);
    if v < 0.17 {
        for beacon in &frame.beacons {
            rgb = blend_assembly_beacon(rgb, sx, v, beacon);
        }
    }
    rgb
}

/// Width and height of the looping tech-base corridor grid in map tiles.
const CORRIDOR_MAP_SIZE: usize = 16;
/// Closed-loop figure-8 patrol circuit duration in milliseconds (~24 seconds per complete loop).
const CORRIDOR_LOOP_PERIOD_MS: u64 = 24_000;
/// Number of closed-loop Catmull-Rom patrol waypoints tracing the tech-base corridor loop.
const CORRIDOR_WAYPOINT_COUNT: usize = 12;
/// Maximum DDA raymarch grid steps before terminating a ray in deep corridor distance fog.
const CORRIDOR_MAX_DDA_STEPS: usize = 24;
/// Number of depth-sorted clean-room procedural pixel billboards placed along the patrol loop.
const CORRIDOR_SPRITE_COUNT: usize = 3;
/// Half-width of the raycaster projection plane controlling horizontal field of view (~92 degrees).
const CORRIDOR_CAMERA_PLANE_LEN: f32 = 1.04;
/// Vertical projection scale mapping perpendicular wall distance into normalized bar half-height.
const CORRIDOR_WALL_HEIGHT_SCALE: f32 = 0.48;
/// Distance fog attenuation rate blending distant walls, ceiling, and floor into warm charcoal shadow.
const CORRIDOR_FOG_DENSITY: f32 = 0.24;
/// Deep charcoal-ember corridor fog color approached at long ray distances.
const CORRIDOR_FOG_RGB: (f32, f32, f32) = (0.032, 0.030, 0.040);

/// 16x16 closed-loop sci-fi tech-base corridor grid (`0` = open, `1` = bolted steel, `2` = stone bricks, `3` = hazard bulkhead, `4` = glowing terminal bank).
const CORRIDOR_MAP: [[u8; CORRIDOR_MAP_SIZE]; CORRIDOR_MAP_SIZE] = [
    [1, 1, 1, 1, 4, 1, 1, 3, 3, 1, 1, 4, 1, 1, 1, 1],
    [1, 2, 2, 1, 0, 0, 3, 0, 0, 3, 0, 0, 1, 2, 2, 1],
    [1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 2, 1],
    [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1],
    [4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4],
    [1, 0, 0, 0, 0, 3, 4, 2, 2, 4, 3, 0, 0, 0, 0, 1],
    [1, 3, 0, 0, 0, 4, 1, 1, 1, 1, 4, 0, 0, 0, 3, 1],
    [3, 0, 0, 0, 0, 2, 1, 0, 0, 1, 2, 0, 0, 0, 0, 3],
    [3, 0, 0, 0, 0, 2, 1, 0, 0, 1, 2, 0, 0, 0, 0, 3],
    [1, 3, 0, 0, 0, 4, 1, 1, 1, 1, 4, 0, 0, 0, 3, 1],
    [1, 0, 0, 0, 0, 3, 4, 2, 2, 4, 3, 0, 0, 0, 0, 1],
    [4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4],
    [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1],
    [1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 2, 1],
    [1, 2, 2, 1, 0, 0, 3, 0, 0, 3, 0, 0, 1, 2, 2, 1],
    [1, 1, 1, 1, 4, 1, 1, 3, 3, 1, 1, 4, 1, 1, 1, 1],
];

/// Closed-loop beveled-corner patrol waypoints circling the central tech-base reactor in `CORRIDOR_MAP`.
const CORRIDOR_WAYPOINTS: [(f32, f32); CORRIDOR_WAYPOINT_COUNT] = [
    (5.0, 3.5),
    (8.0, 3.5),
    (11.0, 3.5),
    (12.5, 5.0),
    (12.5, 8.0),
    (12.5, 11.0),
    (11.0, 12.5),
    (8.0, 12.5),
    (5.0, 12.5),
    (3.5, 11.0),
    (3.5, 8.0),
    (3.5, 5.0),
];

/// Clean-room procedural pixel billboard archetypes placed along the corridor circuit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CorridorSpriteKind {
    /// Hovering security drone orb with glowing emerald/amber visor eye.
    SecurityDrone,
    /// Glowing cyan-blue crystalline energy core beacon on an industrial pedestal.
    EnergyBeacon,
    /// Friendly pixel Pincer crab cameo peeking down a side corridor.
    PincerCrab,
}

/// Static world placement and scale specification for one corridor pixel billboard.
#[derive(Clone, Copy)]
struct CorridorSpriteSpec {
    /// World X coordinate in map tile units.
    x: f32,
    /// World Y coordinate in map tile units.
    y: f32,
    /// Billboard visual height scale relative to full wall height.
    scale: f32,
    /// Baseline vertical offset relative to the corridor horizon (`+` lowers toward floor).
    vertical_offset: f32,
    /// Clean-room procedural sprite archetype.
    kind: CorridorSpriteKind,
}

/// Three clean-room procedural pixel billboards positioned along the corridor loop.
const CORRIDOR_SPRITE_SPECS: [CorridorSpriteSpec; CORRIDOR_SPRITE_COUNT] = [
    CorridorSpriteSpec {
        x: 13.25,
        y: 7.75,
        scale: 0.72,
        vertical_offset: -0.02,
        kind: CorridorSpriteKind::SecurityDrone,
    },
    CorridorSpriteSpec {
        x: 8.00,
        y: 13.85,
        scale: 0.80,
        vertical_offset: 0.08,
        kind: CorridorSpriteKind::EnergyBeacon,
    },
    CorridorSpriteSpec {
        x: 1.85,
        y: 7.80,
        scale: 0.70,
        vertical_offset: 0.12,
        kind: CorridorSpriteKind::PincerCrab,
    },
];

/// Precomputed screen-space projection and depth-sorted metadata for one corridor billboard.
#[derive(Clone, Copy)]
struct CorridorBillboard {
    /// Whether this billboard lies in front of the camera and within fog range.
    visible: bool,
    /// Camera-space forward depth used for back-to-front sorting and per-column z-buffer clipping.
    depth: f32,
    /// Left edge in normalized `[0, 1]` screen X coordinates.
    u_min: f32,
    /// Right edge in normalized `[0, 1]` screen X coordinates.
    u_max: f32,
    /// Reciprocal horizontal screen span `1 / (u_max - u_min)`.
    inv_u_span: f32,
    /// Top edge in normalized `[0, 1]` screen Y coordinates.
    v_min: f32,
    /// Bottom edge in normalized `[0, 1]` screen Y coordinates.
    v_max: f32,
    /// Reciprocal vertical screen span `1 / (v_max - v_min)`.
    inv_v_span: f32,
    /// Precomputed distance fog factor for this billboard's depth.
    fog: f32,
    /// Procedural sprite archetype.
    kind: CorridorSpriteKind,
}

impl CorridorBillboard {
    /// Returns an off-screen inactive billboard slot for stack array initialization.
    const fn hidden() -> Self {
        Self {
            visible: false,
            depth: 100.0,
            u_min: 0.0,
            u_max: 0.0,
            inv_u_span: 1.0,
            v_min: 0.0,
            v_max: 0.0,
            inv_v_span: 1.0,
            fog: 0.0,
            kind: CorridorSpriteKind::SecurityDrone,
        }
    }
}

/// Precomputed stack-only camera pose and depth-sorted billboards for one Corridor Crawl frame.
#[derive(Clone, Copy)]
struct CorridorCrawlFrame {
    /// Normalized patrol loop progress in `[0.0, 1.0)`.
    loop_t: f32,
    /// Camera world X position in map tile coordinates.
    cam_x: f32,
    /// Camera world Y position in map tile coordinates.
    cam_y: f32,
    /// Unit camera forward vector X component.
    dir_x: f32,
    /// Unit camera forward vector Y component.
    dir_y: f32,
    /// Right-pointing camera projection plane X component.
    plane_x: f32,
    /// Right-pointing camera projection plane Y component.
    plane_y: f32,
    /// Vertical horizon coordinate shifted subtly by walking head-bob.
    horizon_v: f32,
    /// Depth-sorted (back-to-front) pixel billboards projected once per frame.
    sprites: [CorridorBillboard; CORRIDOR_SPRITE_COUNT],
}

/// Precomputed per-column DDA raycast result hoisted once per frame in `CorridorCrawlTables`.
#[derive(Clone, Copy)]
struct CorridorColumnHit {
    /// Column ray direction X component used for perspective floor/ceiling texturing.
    ray_dir_x: f32,
    /// Column ray direction Y component used for perspective floor/ceiling texturing.
    ray_dir_y: f32,
    /// Perpendicular wall distance serving as both projection scale and per-column z-buffer.
    perp_dist: f32,
    /// Normalized top screen coordinate of the wall slice.
    wall_top: f32,
    /// Normalized bottom screen coordinate of the wall slice.
    wall_bottom: f32,
    /// Reciprocal projected wall height `1 / (wall_bottom - wall_top)`.
    inv_wall_h: f32,
    /// Horizontal wall texture coordinate in `[0.0, 1.0)`.
    tex_u: f32,
    /// Side-face directional light scalar (`1.0` for E/W hits, `0.78` for N/S hits).
    side_shade: f32,
    /// Precomputed distance fog factor at `perp_dist`.
    wall_fog: f32,
    /// Procedural wall material ID (`1..=4`).
    material: u8,
}

impl CorridorColumnHit {
    /// Returns a default distant column hit for stack array initialization.
    const fn empty() -> Self {
        Self {
            ray_dir_x: 1.0,
            ray_dir_y: 0.0,
            perp_dist: 16.0,
            wall_top: 0.5,
            wall_bottom: 0.5,
            inv_wall_h: 1.0,
            tex_u: 0.0,
            side_shade: 1.0,
            wall_fog: 0.0,
            material: 1,
        }
    }
}

/// Safely reads one tile from `CORRIDOR_MAP`, treating out-of-bounds cells as solid steel walls.
#[inline]
fn corridor_map_cell(map_x: i32, map_y: i32) -> u8 {
    let Ok(ux) = usize::try_from(map_x) else {
        return 1;
    };
    let Ok(uy) = usize::try_from(map_y) else {
        return 1;
    };
    if ux < CORRIDOR_MAP_SIZE && uy < CORRIDOR_MAP_SIZE {
        CORRIDOR_MAP[uy][ux]
    } else {
        1
    }
}

/// Evaluates one scalar uniform Catmull-Rom spline coordinate over control points `(p0, p1, p2, p3)` at `t`.
#[inline]
fn catmull_rom_1d(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

/// Samples a smooth closed-loop world `(x, y)` coordinate along `CORRIDOR_WAYPOINTS` at normalized `loop_t`.
fn sample_corridor_path(loop_t: f32) -> (f32, f32) {
    let wrapped = wrap_positive(loop_t, 1.0);
    let scaled = wrapped * (CORRIDOR_WAYPOINT_COUNT as f32);
    let idx = (scaled.floor() as usize) % CORRIDOR_WAYPOINT_COUNT;
    let local_t = scaled - scaled.floor();
    let i0 = (idx + CORRIDOR_WAYPOINT_COUNT - 1) % CORRIDOR_WAYPOINT_COUNT;
    let i1 = idx;
    let i2 = (idx + 1) % CORRIDOR_WAYPOINT_COUNT;
    let i3 = (idx + 2) % CORRIDOR_WAYPOINT_COUNT;
    let p0 = CORRIDOR_WAYPOINTS[i0];
    let p1 = CORRIDOR_WAYPOINTS[i1];
    let p2 = CORRIDOR_WAYPOINTS[i2];
    let p3 = CORRIDOR_WAYPOINTS[i3];
    (
        catmull_rom_1d(p0.0, p1.0, p2.0, p3.0, local_t),
        catmull_rom_1d(p0.1, p1.1, p2.1, p3.1, local_t),
    )
}

/// Computes smooth non-exponential corridor distance fog visibility in `(0.0, 1.0]` for `dist`.
#[inline]
fn corridor_fog(dist: f32) -> f32 {
    let d = dist.max(0.0);
    1.0 / (1.0 + d * CORRIDOR_FOG_DENSITY + d * d * (CORRIDOR_FOG_DENSITY * 0.42))
}

impl CorridorCrawlFrame {
    /// Precomputes the closed-loop patrol camera pose, head-bob, and depth-sorted billboards for `phase_ms`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let loop_ms = phase_ms % CORRIDOR_LOOP_PERIOD_MS;
        let loop_t = (loop_ms as f32) / (CORRIDOR_LOOP_PERIOD_MS as f32);

        let (cam_x, cam_y) = sample_corridor_path(loop_t);
        let (ahead_x, ahead_y) = sample_corridor_path(wrap_positive(loop_t + 0.032, 1.0));
        let raw_dx = ahead_x - cam_x;
        let raw_dy = ahead_y - cam_y;
        let len = (raw_dx * raw_dx + raw_dy * raw_dy).sqrt();
        let (dir_x, dir_y) = if len > 1e-6 {
            (raw_dx / len, raw_dy / len)
        } else {
            (1.0, 0.0)
        };
        let plane_x = -dir_y * CORRIDOR_CAMERA_PLANE_LEN;
        let plane_y = dir_x * CORRIDOR_CAMERA_PLANE_LEN;
        let head_bob = 0.018 * fast_sin(loop_t * TAU * 8.0);
        let horizon_v = 0.50 + head_bob;

        let det = plane_x * dir_y - dir_x * plane_y;
        let inv_det = if det.abs() > 1e-6 { 1.0 / det } else { 1.0 };
        let sprite_aspect = aspect.clamp(1.0, 10.0);

        let mut sprites = [CorridorBillboard::hidden(); CORRIDOR_SPRITE_COUNT];
        for (slot, spec) in sprites.iter_mut().zip(CORRIDOR_SPRITE_SPECS.iter()) {
            let rel_x = spec.x - cam_x;
            let rel_y = spec.y - cam_y;
            let transform_x = inv_det * (dir_y * rel_x - dir_x * rel_y);
            let transform_y = inv_det * (-plane_y * rel_x + plane_x * rel_y);
            if transform_y > 0.28 && transform_y < 11.5 {
                let center_u = 0.5 * (1.0 + transform_x / transform_y);
                let half_v = (CORRIDOR_WALL_HEIGHT_SCALE * spec.scale / transform_y).min(0.95);
                let bob = match spec.kind {
                    CorridorSpriteKind::SecurityDrone => 0.048 * fast_sin(loop_t * TAU * 8.0),
                    CorridorSpriteKind::EnergyBeacon => 0.022 * fast_sin(loop_t * TAU * 10.0 + 1.2),
                    CorridorSpriteKind::PincerCrab => {
                        0.018 * fast_sin(loop_t * TAU * 6.0 + 2.4).abs()
                    }
                };
                let center_v = horizon_v + (spec.vertical_offset + bob) / transform_y;
                let half_u = half_v / sprite_aspect;
                let u_min = center_u - half_u;
                let u_max = center_u + half_u;
                let v_min = center_v - half_v;
                let v_max = center_v + half_v;
                if u_max > 0.0 && u_min < 1.0 && v_max > 0.0 && v_min < 1.0 {
                    *slot = CorridorBillboard {
                        visible: true,
                        depth: transform_y,
                        u_min,
                        u_max,
                        inv_u_span: 1.0 / (u_max - u_min).max(1e-5),
                        v_min,
                        v_max,
                        inv_v_span: 1.0 / (v_max - v_min).max(1e-5),
                        fog: corridor_fog(transform_y),
                        kind: spec.kind,
                    };
                }
            }
        }

        if sprites[0].depth < sprites[1].depth {
            sprites.swap(0, 1);
        }
        if sprites[1].depth < sprites[2].depth {
            sprites.swap(1, 2);
        }
        if sprites[0].depth < sprites[1].depth {
            sprites.swap(0, 1);
        }

        Self {
            loop_t,
            cam_x,
            cam_y,
            dir_x,
            dir_y,
            plane_x,
            plane_y,
            horizon_v,
            sprites,
        }
    }
}

/// Casts a single DDA ray through `CORRIDOR_MAP` for horizontal screen coordinate `u`.
fn cast_corridor_column(u: f32, frame: &CorridorCrawlFrame) -> CorridorColumnHit {
    let camera_x = 2.0 * u - 1.0;
    let ray_dir_x = frame.dir_x + frame.plane_x * camera_x;
    let ray_dir_y = frame.dir_y + frame.plane_y * camera_x;

    let delta_dist_x = if ray_dir_x.abs() < 1e-6 {
        1e6
    } else {
        (1.0 / ray_dir_x).abs()
    };
    let delta_dist_y = if ray_dir_y.abs() < 1e-6 {
        1e6
    } else {
        (1.0 / ray_dir_y).abs()
    };

    let mut map_x = frame.cam_x.floor() as i32;
    let mut map_y = frame.cam_y.floor() as i32;

    let (step_x, mut side_dist_x) = if ray_dir_x < 0.0 {
        (-1, (frame.cam_x - map_x as f32) * delta_dist_x)
    } else {
        (1, (map_x as f32 + 1.0 - frame.cam_x) * delta_dist_x)
    };
    let (step_y, mut side_dist_y) = if ray_dir_y < 0.0 {
        (-1, (frame.cam_y - map_y as f32) * delta_dist_y)
    } else {
        (1, (map_y as f32 + 1.0 - frame.cam_y) * delta_dist_y)
    };

    let mut hit_side = false;
    let mut material = 1u8;
    for _ in 0..CORRIDOR_MAX_DDA_STEPS {
        if side_dist_x < side_dist_y {
            side_dist_x += delta_dist_x;
            map_x += step_x;
            hit_side = false;
        } else {
            side_dist_y += delta_dist_y;
            map_y += step_y;
            hit_side = true;
        }
        let cell = corridor_map_cell(map_x, map_y);
        if cell != 0 {
            material = cell;
            break;
        }
    }

    let raw_dist = if hit_side {
        side_dist_y - delta_dist_y
    } else {
        side_dist_x - delta_dist_x
    };
    let perp_dist = raw_dist.clamp(0.08, 16.0);
    let wall_x = if hit_side {
        frame.cam_x + perp_dist * ray_dir_x
    } else {
        frame.cam_y + perp_dist * ray_dir_y
    };
    let tex_u = (wall_x - wall_x.floor()).clamp(0.0, 0.999);
    let half_h = (CORRIDOR_WALL_HEIGHT_SCALE / perp_dist).min(3.5);
    let wall_top = frame.horizon_v - half_h;
    let wall_bottom = frame.horizon_v + half_h;
    let inv_wall_h = 1.0 / (2.0 * half_h).max(1e-4);
    let side_shade = if hit_side { 0.76 } else { 1.0 };
    let wall_fog = corridor_fog(perp_dist);

    CorridorColumnHit {
        ray_dir_x,
        ray_dir_y,
        perp_dist,
        wall_top,
        wall_bottom,
        inv_wall_h,
        tex_u,
        side_shade,
        wall_fog,
        material,
    }
}

/// Evaluates one of the 4 clean-room procedural retro wall textures with anti-aliased seams, directional shading, and distance fog.
#[inline]
fn sample_corridor_wall(
    material: u8,
    tex_u: f32,
    tex_v: f32,
    side_shade: f32,
    wall_fog: f32,
    loop_t: f32,
) -> (f32, f32, f32) {
    let mut emissive = (0.0f32, 0.0f32, 0.0f32);

    let base = match material {
        1 => {
            let plate_grad = 0.86 + 0.24 * (1.0 - (tex_v - 0.50).abs() * 1.4);
            let mut rgb = (0.25 * plate_grad, 0.28 * plate_grad, 0.34 * plate_grad);
            let trim_mask =
                (1.0 - smoothstep(0.06, 0.13, tex_v)).max(smoothstep(0.87, 0.94, tex_v));
            let seam_h = (1.0 - smoothstep(0.015, 0.055, (tex_v - 0.50).abs()))
                .max(1.0 - smoothstep(0.012, 0.045, (tex_v - 0.15).abs()))
                .max(1.0 - smoothstep(0.012, 0.045, (tex_v - 0.85).abs()));
            let seam_v = (1.0 - smoothstep(0.03, 0.09, tex_u)).max(smoothstep(0.91, 0.97, tex_u));
            rgb = lerp_rgb(rgb, (0.12, 0.14, 0.18), seam_h.max(seam_v) * 0.85);
            rgb = lerp_rgb(rgb, (0.14, 0.16, 0.20), trim_mask);
            let rivet_x = (1.0 - smoothstep(0.02, 0.07, (tex_u - 0.16).abs()))
                .max(1.0 - smoothstep(0.02, 0.07, (tex_u - 0.84).abs()));
            let rivet_y = (1.0 - smoothstep(0.02, 0.07, (tex_v - 0.24).abs()))
                .max(1.0 - smoothstep(0.02, 0.07, (tex_v - 0.76).abs()));
            rgb = lerp_rgb(rgb, (0.44, 0.48, 0.54), rivet_x * rivet_y * 0.75);
            rgb
        }
        2 => {
            let row = (tex_v * 4.0).floor();
            let row_frac = tex_v * 4.0 - row;
            let offset_u = wrap_positive(tex_u + ((row as i32) & 1) as f32 * 0.25, 1.0);
            let col = (offset_u * 2.0).floor();
            let col_frac = offset_u * 2.0 - col;
            let mortar_v =
                (1.0 - smoothstep(0.08, 0.22, row_frac)).max(smoothstep(0.86, 0.98, row_frac));
            let mortar_u =
                (1.0 - smoothstep(0.05, 0.15, col_frac)).max(smoothstep(0.90, 0.99, col_frac));
            let mortar = mortar_v.max(mortar_u);
            let hash = (((row as i32) * 13 + (col as i32) * 7).rem_euclid(5)) as f32;
            let tone = 0.86 + hash * 0.06;
            let bevel = 0.94 + 0.14 * (1.0 - smoothstep(0.15, 0.55, row_frac));
            let brick = (
                0.30 * tone * bevel,
                0.23 * tone * bevel,
                0.19 * tone * bevel,
            );
            lerp_rgb(brick, (0.09, 0.08, 0.08), mortar * 0.88)
        }
        3 => {
            let band_top = smoothstep(0.11, 0.17, tex_v) * (1.0 - smoothstep(0.30, 0.36, tex_v));
            let band_bot = smoothstep(0.64, 0.70, tex_v) * (1.0 - smoothstep(0.83, 0.89, tex_v));
            let hazard_band = band_top.max(band_bot);
            let stripe_wave = 0.5 + 0.5 * fast_sin((tex_u * 2.5 + tex_v * 2.5) * TAU);
            let stripe_amber = smoothstep(0.32, 0.68, stripe_wave);
            let hazard_col = lerp_rgb((0.10, 0.10, 0.12), (0.86, 0.54, 0.10), stripe_amber);
            let rib = 1.0 - smoothstep(0.03, 0.10, (tex_v - 0.50).abs());
            let frame_col = lerp_rgb((0.19, 0.21, 0.25), (0.31, 0.34, 0.38), rib);
            let edge_frame =
                (1.0 - smoothstep(0.04, 0.11, tex_u)).max(smoothstep(0.89, 0.96, tex_u));
            let base_col = lerp_rgb(frame_col, hazard_col, hazard_band);
            emissive = (
                0.13 * hazard_band * stripe_amber,
                0.07 * hazard_band * stripe_amber,
                0.01 * hazard_band * stripe_amber,
            );
            lerp_rgb(base_col, (0.14, 0.16, 0.20), edge_frame * 0.75)
        }
        _ => {
            let screen_u = smoothstep(0.12, 0.20, tex_u) * (1.0 - smoothstep(0.80, 0.88, tex_u));
            let screen_v = smoothstep(0.15, 0.22, tex_v) * (1.0 - smoothstep(0.58, 0.65, tex_v));
            let screen_mask = screen_u * screen_v;
            let led_u = smoothstep(0.14, 0.22, tex_u) * (1.0 - smoothstep(0.78, 0.86, tex_u));
            let led_v = smoothstep(0.70, 0.75, tex_v) * (1.0 - smoothstep(0.82, 0.87, tex_v));
            let led_mask = led_u * led_v;

            let mut rgb = (0.14, 0.17, 0.21);
            if screen_mask > 0.01 {
                let scanline = 0.82 + 0.18 * fast_sin(tex_v * 38.0);
                let trace = 0.5 + 0.5 * fast_sin(tex_u * 9.0 - loop_t * TAU * 3.0 + tex_v * 6.0);
                let screen_col = lerp_rgb((0.04, 0.12, 0.16), (0.10, 0.38, 0.46), trace);
                rgb = lerp_rgb(rgb, screen_col, screen_mask);
                emissive = add_rgb(
                    emissive,
                    (0.06 * scanline, 0.56 * scanline, 0.66 * scanline),
                    screen_mask * (0.28 + 0.72 * trace),
                );
            }
            if led_mask > 0.01 {
                let led_wave = 0.5 + 0.5 * fast_sin(tex_u * 22.0);
                let pulse = 0.55 + 0.45 * fast_sin(loop_t * TAU * 4.0 + tex_u * 8.0);
                let led_col = lerp_rgb((0.12, 0.66, 0.38), (0.74, 0.44, 0.08), led_wave);
                emissive = add_rgb(emissive, led_col, led_mask * pulse * 0.85);
            }
            rgb
        }
    };

    let lit = (
        base.0 * side_shade,
        base.1 * side_shade,
        base.2 * side_shade,
    );
    let fogged = lerp_rgb(CORRIDOR_FOG_RGB, lit, wall_fog);
    add_rgb(fogged, emissive, 0.25 + 0.75 * wall_fog)
}

/// Evaluates the recessed tech-base ceiling panels with gentle non-strobe warm overhead strip lights.
#[inline]
fn sample_corridor_ceiling(world_x: f32, world_y: f32, fog: f32, loop_t: f32) -> (f32, f32, f32) {
    let tile_x = world_x.floor() as i32;
    let tile_y = world_y.floor() as i32;
    let fx = world_x - world_x.floor();
    let fy = world_y - world_y.floor();
    let seam = (1.0 - smoothstep(0.03, 0.10, fx))
        .max(smoothstep(0.90, 0.97, fx))
        .max(1.0 - smoothstep(0.03, 0.10, fy))
        .max(smoothstep(0.90, 0.97, fy));
    let base = lerp_rgb((0.10, 0.11, 0.14), (0.05, 0.06, 0.08), seam * 0.85);
    let is_light_tile = ((tile_x + tile_y) & 1) == 0;
    let strip_mask = if is_light_tile {
        (1.0 - smoothstep(0.10, 0.22, (fx - 0.50).abs()))
            * (1.0 - smoothstep(0.24, 0.38, (fy - 0.50).abs()))
    } else {
        0.0
    };
    let fogged = lerp_rgb(CORRIDOR_FOG_RGB, base, fog);
    if strip_mask > 0.01 {
        let tile_phase = ((tile_x * 7 + tile_y * 11).rem_euclid(12)) as f32 * 0.52;
        let gentle_hum = 0.88
            + 0.12
                * fast_sin(loop_t * TAU * 4.0 + tile_phase)
                * fast_cos(loop_t * TAU * 3.0 + tile_phase * 0.7);
        let lamp = (0.88 * gentle_hum, 0.72 * gentle_hum, 0.42 * gentle_hum);
        return add_rgb(fogged, lamp, strip_mask * (0.28 + 0.72 * fog));
    }
    fogged
}

/// Evaluates the gunmetal tiled corridor floor with subtle warm ember grate shimmer in side/atrium channels.
#[inline]
fn sample_corridor_floor(world_x: f32, world_y: f32, fog: f32, loop_t: f32) -> (f32, f32, f32) {
    let tile_x = world_x.floor() as i32;
    let tile_y = world_y.floor() as i32;
    let fx = world_x - world_x.floor();
    let fy = world_y - world_y.floor();
    let seam = (1.0 - smoothstep(0.03, 0.10, fx))
        .max(smoothstep(0.90, 0.97, fx))
        .max(1.0 - smoothstep(0.03, 0.10, fy))
        .max(smoothstep(0.90, 0.97, fy));
    let checker = if ((tile_x + tile_y) & 1) == 0 {
        1.0
    } else {
        0.86
    };
    let base = lerp_rgb(
        (0.15 * checker, 0.16 * checker, 0.19 * checker),
        (0.07, 0.08, 0.10),
        seam * 0.80,
    );
    let mut fogged = lerp_rgb(CORRIDOR_FOG_RGB, base, fog);

    let alcove_grate = if tile_x == 1 || tile_x == 14 || tile_y == 1 || tile_y == 14 {
        (1.0 - smoothstep(0.18, 0.34, (fx - 0.50).abs()))
            * (1.0 - smoothstep(0.18, 0.34, (fy - 0.50).abs()))
    } else {
        0.0
    };
    let reactor_channel = if ((tile_x == 4 || tile_x == 11) && (5..=10).contains(&tile_y))
        || ((tile_y == 4 || tile_y == 11) && (5..=10).contains(&tile_x))
    {
        (1.0 - smoothstep(0.08, 0.18, (fx - 0.50).abs()))
            .max(1.0 - smoothstep(0.08, 0.18, (fy - 0.50).abs()))
    } else {
        0.0
    };
    let grate_mask = alcove_grate.max(reactor_channel);
    if grate_mask > 0.01 {
        let bar = 0.5 + 0.5 * fast_sin(fx * TAU * 4.0);
        let shimmer = 0.80 + 0.20 * fast_sin(loop_t * TAU * 4.0 + world_x * 1.5 + world_y * 1.2);
        let ember = (0.82 * shimmer, 0.32 * shimmer, 0.08 * shimmer);
        fogged = add_rgb(fogged, ember, grate_mask * bar * (0.25 + 0.75 * fog));
    }

    fogged
}

/// Evaluates one clean-room procedural pixel billboard at local sprite coordinates `(su, sv)` in `[0, 1)`.
#[inline]
fn sample_corridor_sprite(
    kind: CorridorSpriteKind,
    su: f32,
    sv: f32,
    fog: f32,
    loop_t: f32,
) -> Option<(f32, f32, f32, f32)> {
    let px = (su * 12.0).floor() as i32;
    let py = (sv * 12.0).floor() as i32;
    let dx = (su - 0.5) * 2.0;
    let dy = (sv - 0.5) * 2.0;

    match kind {
        CorridorSpriteKind::SecurityDrone => {
            let r2 = dx * dx + dy * dy;
            if r2 < 0.62 {
                let in_visor = (py == 5 || py == 6) && (3..=8).contains(&px);
                if in_visor {
                    let scan = 0.5 + 0.5 * fast_sin(loop_t * TAU * 6.0);
                    let eye_col = lerp_rgb((0.18, 0.96, 0.52), (0.98, 0.66, 0.14), scan);
                    let lit = lerp_rgb(CORRIDOR_FOG_RGB, eye_col, 0.35 + 0.65 * fog);
                    return Some((lit.0, lit.1, lit.2, 1.0));
                }
                let shade = (1.0 - r2 * 0.65).clamp(0.35, 1.0);
                let shell = lerp_rgb(
                    CORRIDOR_FOG_RGB,
                    (0.36 * shade, 0.42 * shade, 0.48 * shade),
                    fog,
                );
                Some((shell.0, shell.1, shell.2, 1.0))
            } else if (py == 5 || py == 6) && (px == 0 || px == 1 || px == 10 || px == 11) {
                let pod = lerp_rgb(CORRIDOR_FOG_RGB, (0.24, 0.28, 0.34), fog);
                Some((pod.0, pod.1, pod.2, 0.95))
            } else {
                None
            }
        }
        CorridorSpriteKind::EnergyBeacon => {
            let diamond = dx.abs() + (dy + 0.12).abs();
            if diamond < 0.58 {
                let pulse = 0.72 + 0.28 * fast_sin(loop_t * TAU * 10.0);
                let core = if diamond < 0.26 {
                    (0.76 * pulse, 0.98 * pulse, 1.00 * pulse)
                } else {
                    (0.14 * pulse, 0.74 * pulse, 0.98 * pulse)
                };
                let lit = lerp_rgb(CORRIDOR_FOG_RGB, core, 0.40 + 0.60 * fog);
                Some((lit.0, lit.1, lit.2, 0.96))
            } else if (9..=11).contains(&py) && (3..=8).contains(&px) {
                let base = lerp_rgb(CORRIDOR_FOG_RGB, (0.24, 0.27, 0.32), fog);
                Some((base.0, base.1, base.2, 1.0))
            } else {
                None
            }
        }
        CorridorSpriteKind::PincerCrab => {
            let claw_lift = if fast_sin(loop_t * TAU * 6.0) > 0.0 {
                0
            } else {
                1
            };
            let in_left_claw = (px == 1 || px == 2)
                && (py == 2 + claw_lift || py == 3 + claw_lift || py == 4 + claw_lift);
            let in_right_claw = (px == 9 || px == 10)
                && (py == 2 + claw_lift || py == 3 + claw_lift || py == 4 + claw_lift);
            let in_shell = (4..=8).contains(&py) && (3..=8).contains(&px);
            let in_legs = (py == 9 || py == 10) && (px == 2 || px == 4 || px == 7 || px == 9);
            let in_eyes = py == 5 && (px == 4 || px == 7);

            if in_eyes {
                let eye = lerp_rgb(CORRIDOR_FOG_RGB, (0.98, 0.96, 0.88), 0.35 + 0.65 * fog);
                Some((eye.0, eye.1, eye.2, 1.0))
            } else if in_shell || in_left_claw || in_right_claw || in_legs {
                let coral = if in_left_claw || in_right_claw {
                    (0.96, 0.46, 0.26)
                } else {
                    (0.88, 0.34, 0.22)
                };
                let lit = lerp_rgb(CORRIDOR_FOG_RGB, coral, 0.30 + 0.70 * fog);
                Some((lit.0, lit.1, lit.2, 1.0))
            } else {
                None
            }
        }
    }
}

/// Shades one Corridor Crawl pixel using a precomputed per-column DDA hit and hoisted row distance.
#[inline]
fn shade_corridor_pixel(
    u: f32,
    v: f32,
    row_dist: f32,
    row_fog: f32,
    hit: &CorridorColumnHit,
    frame: &CorridorCrawlFrame,
) -> (f32, f32, f32) {
    let mut rgb = if v >= hit.wall_top && v <= hit.wall_bottom {
        let tex_v = ((v - hit.wall_top) * hit.inv_wall_h).clamp(0.0, 0.999);
        sample_corridor_wall(
            hit.material,
            hit.tex_u,
            tex_v,
            hit.side_shade,
            hit.wall_fog,
            frame.loop_t,
        )
    } else {
        let world_x = frame.cam_x + hit.ray_dir_x * row_dist;
        let world_y = frame.cam_y + hit.ray_dir_y * row_dist;
        if v < hit.wall_top {
            sample_corridor_ceiling(world_x, world_y, row_fog, frame.loop_t)
        } else {
            sample_corridor_floor(world_x, world_y, row_fog, frame.loop_t)
        }
    };

    for sprite in &frame.sprites {
        if sprite.visible
            && sprite.depth < hit.perp_dist
            && u >= sprite.u_min
            && u <= sprite.u_max
            && v >= sprite.v_min
            && v <= sprite.v_max
        {
            let su = ((u - sprite.u_min) * sprite.inv_u_span).clamp(0.0, 0.999);
            let sv = ((v - sprite.v_min) * sprite.inv_v_span).clamp(0.0, 0.999);
            if let Some((sr, sg, sb, sa)) =
                sample_corridor_sprite(sprite.kind, su, sv, sprite.fog, frame.loop_t)
            {
                rgb = lerp_rgb(rgb, (sr, sg, sb), sa);
            }
        }
    }

    rgb
}

/// Corridor Crawl: retro 2.5D first-person raycaster patrolling a looping tech-base corridor with depth-sorted pixel billboards.
fn render_corridor_crawl_pixel(u: f32, v: f32, frame: &CorridorCrawlFrame) -> (f32, f32, f32) {
    let hit = cast_corridor_column(u, frame);
    let dy = (v - frame.horizon_v).abs().max(0.015);
    let row_dist = (CORRIDOR_WALL_HEIGHT_SCALE / dy).min(14.0);
    let row_fog = corridor_fog(row_dist);
    shade_corridor_pixel(u, v, row_dist, row_fog, &hit, frame)
}

/// Seamless loop period in milliseconds for Torchlit Dungeon torch flicker and rising embers (24 seconds).
const DUNGEON_LOOP_PERIOD_MS: u64 = 24_000;
/// Seamless loop duration in seconds matching `DUNGEON_LOOP_PERIOD_MS`.
const DUNGEON_LOOP_PERIOD_SECS: f32 = 24.0;
/// Base angular frequency `2 * pi / 24.0` so integer harmonics wrap identically across `DUNGEON_LOOP_PERIOD_MS`.
const DUNGEON_BASE_OMEGA: f32 = TAU / DUNGEON_LOOP_PERIOD_SECS;
/// Number of twin symmetrical foreground iron-bracketed wall torches flanking the central stone archway.
const DUNGEON_TORCH_COUNT: usize = 2;
/// Number of dim distant corridor torches recessed deeper inside the stone archway for depth.
const DUNGEON_CORRIDOR_TORCH_COUNT: usize = 2;
/// Total rising ember/spark particles emitted deterministically across both foreground wall torches.
const DUNGEON_EMBER_COUNT: usize = 12;
/// Normalized horizontal anchors of the twin foreground wall torches (~28% and ~72% width).
const DUNGEON_TORCH_U: [f32; DUNGEON_TORCH_COUNT] = [0.28, 0.72];
/// Normalized horizontal anchors of the two distant corridor torches recessed inside the archway.
const DUNGEON_CORRIDOR_TORCH_U: [f32; DUNGEON_CORRIDOR_TORCH_COUNT] = [0.435, 0.565];
/// Vertical center of the foreground iron brazier fire-bowl lip where flames rise upward.
const DUNGEON_TORCH_CUP_V: f32 = 0.56;
/// Vertical center of the recessed corridor torch flames deeper inside the doorway.
const DUNGEON_CORRIDOR_TORCH_CUP_V: f32 = 0.62;
/// Inner half-width of the recessed central stone archway opening in normalized horizontal coordinates.
const DUNGEON_ARCH_INNER_HALF_U: f32 = 0.118;
/// Outer half-width of the beveled voussoir stone arch ring framing the doorway.
const DUNGEON_ARCH_OUTER_HALF_U: f32 = 0.165;
/// Vertical top coordinate of the weathered flagstone floor threshold along the bottom of the banner.
const DUNGEON_FLOOR_V: f32 = 0.87;

/// Precomputed per-frame flicker, sway, and light pose for one foreground wall torch in Torchlit Dungeon.
#[derive(Clone, Copy)]
struct DungeonTorchState {
    /// Aspect-scaled horizontal center of the torch bracket and flame base.
    sx: f32,
    /// Dynamic firelight intensity multiplier modulated smoothly by layered harmonics.
    flicker: f32,
    /// Subtle flickering light source horizontal position in aspect-scaled units.
    light_sx: f32,
    /// Subtle flickering light source vertical position in normalized bar height.
    light_v: f32,
    /// Primary horizontal flame tip sway amplitude in aspect-scaled units.
    sway_primary: f32,
    /// Secondary flame tongue sway amplitude in aspect-scaled units.
    sway_secondary: f32,
    /// Active vertical flame height from brazier lip upward toward the top edge.
    flame_height: f32,
    /// Animated vertical reach of the left dancing flame lick.
    lick_left: f32,
    /// Animated vertical reach of the right dancing flame lick.
    lick_right: f32,
    /// Per-torch static harmonic phase offset separating left and right flicker rhythms.
    phase: f32,
}

/// Precomputed per-frame flicker and sway for one distant corridor torch inside the recessed archway.
#[derive(Clone, Copy)]
struct DungeonCorridorTorchState {
    /// Aspect-scaled horizontal center of the recessed corridor torch.
    sx: f32,
    /// Dimmer flickering intensity inside the shadowed doorway passage.
    flicker: f32,
    /// Horizontal tip sway of the miniature distant flame.
    sway: f32,
}

/// Precomputed per-frame position, radius, and ember glow color for one rising spark particle.
#[derive(Clone, Copy)]
struct DungeonEmberState {
    /// Aspect-scaled horizontal position of the drifting ember.
    sx: f32,
    /// Normalized vertical position of the rising ember (`0.0` top .. `1.0` bottom).
    v: f32,
    /// Aspect-scaled glow radius of the ember core.
    radius: f32,
    /// Additive RGB ember color pre-multiplied by lifecycle fade.
    rgb: (f32, f32, f32),
}

/// Stack-only precomputed scene snapshot for one Torchlit Dungeon frame (`0` heap allocations).
#[derive(Clone, Copy)]
struct TorchlitDungeonFrame {
    /// Frame aspect ratio (`width / height`) keeping bricks, flames, and firelight proportional.
    aspect: f32,
    /// Seamless wrapped loop time in seconds (`[0.0, 24.0)`).
    secs: f32,
    /// Base harmonic phase in `[0.0, TAU)` derived from `secs`.
    omega_t: f32,
    /// Effective horizontal brick pitch scale clamped for very narrow test dimensions.
    stone_scale: f32,
    /// Twin foreground iron-bracketed wall torches flanking the stone archway.
    torches: [DungeonTorchState; DUNGEON_TORCH_COUNT],
    /// Distant dim corridor torches deeper inside the central archway.
    corridor_torches: [DungeonCorridorTorchState; DUNGEON_CORRIDOR_TORCH_COUNT],
    /// Rising glowing ember sparks drifting upward from both foreground torches.
    embers: [DungeonEmberState; DUNGEON_EMBER_COUNT],
}

impl TorchlitDungeonFrame {
    /// Precomputes torch flicker harmonics, light positions, and rising ember states once per frame.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let wrapped_ms = phase_ms % DUNGEON_LOOP_PERIOD_MS;
        let secs = (wrapped_ms as f32) * 0.001;
        let omega_t = secs * DUNGEON_BASE_OMEGA;
        let safe_aspect = aspect.max(0.25);
        let stone_scale = safe_aspect.clamp(2.4, 12.0);

        let mut torches = [DungeonTorchState {
            sx: 0.0,
            flicker: 1.0,
            light_sx: 0.0,
            light_v: 0.42,
            sway_primary: 0.0,
            sway_secondary: 0.0,
            flame_height: 0.44,
            lick_left: 0.28,
            lick_right: 0.28,
            phase: 0.0,
        }; DUNGEON_TORCH_COUNT];

        let torch_phases = [0.35_f32, 2.71_f32];
        for i in 0..DUNGEON_TORCH_COUNT {
            let phase = torch_phases[i];
            let sx = DUNGEON_TORCH_U[i] * safe_aspect;
            let wave_slow = fast_sin(omega_t * 5.0 + phase);
            let wave_mid = fast_sin(omega_t * 11.0 + phase * 1.7 + 0.6);
            let wave_brisk = fast_sin(omega_t * 19.0 + phase * 2.3 + 1.4);
            let wave_tip = fast_sin(omega_t * 29.0 + phase * 3.1 + 2.2);
            let wave_dance = fast_sin(omega_t * 43.0 + phase * 1.9 + 0.4);

            let flicker = (1.00
                + 0.075 * wave_slow
                + 0.055 * wave_mid
                + 0.045 * wave_brisk
                + 0.025 * wave_tip)
                .clamp(0.78, 1.22);
            let light_sx = sx + 0.028 * wave_mid + 0.018 * wave_tip;
            let light_v = 0.40 - 0.025 * wave_slow - 0.016 * wave_brisk;
            let sway_primary = 0.055 * wave_mid + 0.042 * wave_tip;
            let sway_secondary = 0.048 * wave_dance + 0.032 * wave_brisk;
            let flame_height = (0.43 + 0.038 * wave_slow + 0.030 * wave_brisk + 0.018 * wave_dance)
                .clamp(0.34, 0.52);
            let lick_left = (0.28 + 0.065 * wave_tip + 0.040 * wave_mid).clamp(0.16, 0.40);
            let lick_right = (0.27 - 0.055 * wave_dance + 0.045 * wave_brisk).clamp(0.16, 0.40);

            torches[i] = DungeonTorchState {
                sx,
                flicker,
                light_sx,
                light_v,
                sway_primary,
                sway_secondary,
                flame_height,
                lick_left,
                lick_right,
                phase,
            };
        }

        let mut corridor_torches = [DungeonCorridorTorchState {
            sx: 0.0,
            flicker: 0.5,
            sway: 0.0,
        }; DUNGEON_CORRIDOR_TORCH_COUNT];
        let corridor_phases = [1.25_f32, 4.10_f32];
        for i in 0..DUNGEON_CORRIDOR_TORCH_COUNT {
            let phase = corridor_phases[i];
            let sx = DUNGEON_CORRIDOR_TORCH_U[i] * safe_aspect;
            let w1 = fast_sin(omega_t * 7.0 + phase);
            let w2 = fast_sin(omega_t * 17.0 + phase * 2.1);
            let flicker = (0.46 + 0.06 * w1 + 0.04 * w2).clamp(0.32, 0.62);
            let sway = 0.020 * w2 + 0.012 * w1;
            corridor_torches[i] = DungeonCorridorTorchState { sx, flicker, sway };
        }

        let ember_periods: [f32; 6] = [2.4, 3.0, 4.0, 2.4, 3.0, 4.8];
        let ember_offsets: [f32; 6] = [0.08, 0.27, 0.46, 0.63, 0.79, 0.92];
        let ember_drifts: [f32; 6] = [-0.20, 0.14, -0.11, 0.24, -0.16, 0.09];
        let ember_curls: [f32; 6] = [0.065, -0.055, 0.075, -0.060, 0.050, -0.070];

        let mut embers = [DungeonEmberState {
            sx: 0.0,
            v: 0.5,
            radius: 0.02,
            rgb: (0.0, 0.0, 0.0),
        }; DUNGEON_EMBER_COUNT];

        for (i, ember) in embers.iter_mut().enumerate() {
            let torch_idx = i % DUNGEON_TORCH_COUNT;
            let slot = i / DUNGEON_TORCH_COUNT;
            let period = ember_periods[slot];
            let torch_offset = if torch_idx == 0 { 0.0 } else { 0.37 };
            let life = wrap_positive(secs / period + ember_offsets[slot] + torch_offset, 1.0);
            let fade_in = smoothstep(0.0, 0.12, life);
            let fade_out = 1.0 - smoothstep(0.58, 1.0, life);
            let intensity = fade_in * fade_out;
            let dir_sign = if torch_idx == 0 { 1.0 } else { -1.0 };
            let curl_phase = life * TAU * 1.5 + (slot as f32) * 1.3 + torch_offset * TAU;
            let sx = torches[torch_idx].sx
                + (ember_drifts[slot] * dir_sign) * life
                + ember_curls[slot] * fast_sin(curl_phase);
            let v = 0.47 - life * 0.46;
            let radius = (0.044 - 0.020 * life).max(0.018);
            let cool = smoothstep(0.15, 0.85, life);
            let base_rgb = lerp_rgb((1.00, 0.86, 0.38), (0.94, 0.26, 0.04), cool);
            let gain = intensity * (0.72 + 0.28 * torches[torch_idx].flicker);
            *ember = DungeonEmberState {
                sx,
                v,
                radius,
                rgb: (base_rgb.0 * gain, base_rgb.1 * gain, base_rgb.2 * gain),
            };
        }

        Self {
            aspect: safe_aspect,
            secs,
            omega_t,
            stone_scale,
            torches,
            corridor_torches,
            embers,
        }
    }
}

/// Deterministic unit hash in `[0.0, 1.0)` for a discrete dungeon masonry stone block `(row, col)`.
#[inline]
fn dungeon_stone_hash(row: i32, col: i32) -> f32 {
    let mut n = (row.wrapping_mul(374_761_393) ^ col.wrapping_mul(668_265_263)) as u32;
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    n ^= n >> 16;
    ((n & 0x00FF_FFFF) as f32) * (1.0 / 16_777_216.0)
}

/// Smooth deterministic value noise in `[-1.0, 1.0]` used for organic dungeon stone weathering and flame edge curl.
#[inline]
fn dungeon_value_noise(x: f32, y: f32) -> f32 {
    let xi = x.floor();
    let yi = y.floor();
    let xf = x - xi;
    let yf = y - yi;
    let sx = xf * xf * (3.0 - 2.0 * xf);
    let sy = yf * yf * (3.0 - 2.0 * yf);
    let ix = xi as i32;
    let iy = yi as i32;
    let n00 = dungeon_stone_hash(iy, ix);
    let n10 = dungeon_stone_hash(iy, ix.wrapping_add(1));
    let n01 = dungeon_stone_hash(iy.wrapping_add(1), ix);
    let n11 = dungeon_stone_hash(iy.wrapping_add(1), ix.wrapping_add(1));
    let nx0 = n00 + (n10 - n00) * sx;
    let nx1 = n01 + (n11 - n01) * sx;
    (nx0 + (nx1 - nx0) * sy) * 2.0 - 1.0
}

/// Maps normalized flame heat `[0.0, 1.0]` through white-hot core, bright gold, vivid orange, and deep crimson-orange tips.
#[inline]
fn dungeon_flame_ramp(heat: f32) -> (f32, f32, f32) {
    let h = heat.clamp(0.0, 1.0);
    if h > 0.78 {
        let t = smoothstep(0.78, 0.97, h);
        lerp_rgb((1.00, 0.84, 0.28), (1.00, 0.99, 0.92), t)
    } else if h > 0.48 {
        let t = smoothstep(0.48, 0.78, h);
        lerp_rgb((0.99, 0.45, 0.08), (1.00, 0.84, 0.28), t)
    } else {
        let t = smoothstep(0.06, 0.48, h);
        lerp_rgb((0.58, 0.10, 0.02), (0.99, 0.45, 0.08), t)
    }
}

/// Evaluates weathered staggered stone masonry albedo and bevel normal bias at `(sx, v)`.
#[inline]
fn sample_dungeon_wall_masonry(sx: f32, v: f32, stone_scale: f32) -> ((f32, f32, f32), f32) {
    let courses = 4.6_f32;
    let brick_y = v * courses;
    let row_i = brick_y.floor() as i32;
    let row_f = brick_y - brick_y.floor();
    let stagger = if (row_i & 1) != 0 { 0.5 } else { 0.0 };
    let brick_pitch = (0.44 * (stone_scale / 8.888)).clamp(0.24, 0.52);
    let brick_x = sx / brick_pitch + stagger;
    let col_i = brick_x.floor() as i32;
    let col_f = brick_x - brick_x.floor();

    let h_edge = smoothstep(0.0, 0.12, row_f) * smoothstep(0.0, 0.12, 1.0 - row_f);
    let v_edge = smoothstep(0.0, 0.065, col_f) * smoothstep(0.0, 0.065, 1.0 - col_f);
    let stone_mask = h_edge * v_edge;

    let hash_a = dungeon_stone_hash(row_i, col_i);
    let hash_b = dungeon_stone_hash(row_i.wrapping_add(19), col_i.wrapping_add(37));
    let grain = dungeon_value_noise(sx * 4.2, v * 15.0) * 0.055;
    let bevel = smoothstep(0.26, 0.09, row_f) * 0.12 - smoothstep(0.76, 0.93, row_f) * 0.11;

    let base_luma = 0.25 + hash_a * 0.15 + grain + bevel;
    let warm_tint = (hash_b - 0.5) * 0.05;
    let moss_patch = smoothstep(0.62, 0.94, hash_b) * smoothstep(0.45, 0.86, v) * 0.18;
    let stone_rgb = (
        (base_luma + warm_tint - moss_patch * 0.18).clamp(0.10, 0.52),
        (base_luma + moss_patch * 0.14).clamp(0.11, 0.50),
        (base_luma + 0.03 - warm_tint - moss_patch * 0.14).clamp(0.12, 0.54),
    );
    let mortar_rgb = (0.075, 0.078, 0.095);
    let albedo = lerp_rgb(mortar_rgb, stone_rgb, stone_mask);
    (albedo, stone_mask * (0.85 + bevel * 1.4))
}

/// Shades one Torchlit Dungeon pixel `(u, sx, v)` with weathered stone masonry, central archway, flickering torches, embers, and warm radial firelight.
fn shade_torchlit_dungeon_pixel(
    u: f32,
    sx: f32,
    v: f32,
    frame: &TorchlitDungeonFrame,
) -> (f32, f32, f32) {
    let du_center = u - 0.5;
    let abs_du = du_center.abs();
    let inner_dx = du_center / DUNGEON_ARCH_INNER_HALF_U;
    let outer_dx = du_center / DUNGEON_ARCH_OUTER_HALF_U;
    let inner_arch_top = 0.16 + 0.28 * (inner_dx * inner_dx);
    let outer_arch_top = 0.03 + 0.35 * (outer_dx * outer_dx);

    let is_floor = v >= DUNGEON_FLOOR_V;
    let in_arch_opening = !is_floor && abs_du < DUNGEON_ARCH_INNER_HALF_U && v >= inner_arch_top;
    let in_arch_voussoir =
        !is_floor && !in_arch_opening && abs_du < DUNGEON_ARCH_OUTER_HALF_U && v >= outer_arch_top;

    let mut light_warm = 0.0_f32;
    let mut light_hot = 0.0_f32;
    let mut light_dir_bias = 0.0_f32;
    for torch in &frame.torches {
        let dx = sx - torch.light_sx;
        let dv = v - torch.light_v;
        let dist_sq = (dx * 0.56) * (dx * 0.56) + (dv * 0.92) * (dv * 0.92);
        let contrib = torch.flicker / (1.0 + dist_sq * 2.05);
        light_warm += contrib;
        light_hot += torch.flicker / (1.0 + dist_sq * 8.5);
        if abs_du > 0.001 {
            let facing = if (du_center < 0.0) == (dx > 0.0) {
                1.0
            } else {
                0.35
            };
            light_dir_bias += contrib * facing;
        }
    }

    let edge_vignette = 1.0 - smoothstep(0.32, 0.50, abs_du) * 0.52;
    light_warm *= edge_vignette;
    light_hot *= edge_vignette;

    let cool_ambient = (0.042, 0.052, 0.092);
    let fire_mid = (1.05, 0.52, 0.15);
    let fire_near = (1.15, 0.72, 0.28);

    let mut rgb = if in_arch_opening {
        let depth_t = (1.0 - (abs_du / DUNGEON_ARCH_INNER_HALF_U)).clamp(0.0, 1.0);
        let arch_ceiling_dist = (v - inner_arch_top).max(0.0);
        let depth_shade = (0.28 + 0.72 * (1.0 - depth_t * 0.85)).clamp(0.12, 1.0);
        let corridor_floor = smoothstep(0.75, 0.87, v);

        let mut inner_rgb = (
            0.016 * depth_shade,
            0.020 * depth_shade,
            0.036 * depth_shade,
        );

        let rib_ring = smoothstep(0.82, 0.95, fast_sin(depth_t * 14.0 + 0.5).abs())
            * (1.0 - corridor_floor)
            * smoothstep(0.02, 0.16, arch_ceiling_dist);
        inner_rgb = add_rgb(inner_rgb, (0.032, 0.030, 0.044), rib_ring * 0.55);

        let entrance_spill = (1.0 - depth_t) * (1.0 - depth_t) * light_warm * 0.30;
        let floor_spill = corridor_floor * (0.22 + 0.55 * (1.0 - depth_t)) * light_warm * 0.42;
        inner_rgb = add_rgb(inner_rgb, (0.82, 0.36, 0.10), entrance_spill + floor_spill);

        for ct in &frame.corridor_torches {
            let cdx = sx - ct.sx;
            let cdv = v - (DUNGEON_CORRIDOR_TORCH_CUP_V - 0.06);
            let cdist_sq = (cdx * 1.15) * (cdx * 1.15) + (cdv * 1.35) * (cdv * 1.35);
            let cglow = ct.flicker / (1.0 + cdist_sq * 26.0);
            inner_rgb = add_rgb(inner_rgb, (0.88, 0.40, 0.10), cglow * 0.42);

            if (DUNGEON_CORRIDOR_TORCH_CUP_V..=DUNGEON_CORRIDOR_TORCH_CUP_V + 0.12).contains(&v) {
                if cdx.abs() < 0.040 {
                    inner_rgb = lerp_rgb(inner_rgb, (0.14, 0.10, 0.08), 0.80);
                }
            } else if v < DUNGEON_CORRIDOR_TORCH_CUP_V && v > DUNGEON_CORRIDOR_TORCH_CUP_V - 0.22 {
                let ch = (DUNGEON_CORRIDOR_TORCH_CUP_V - v) / 0.22;
                let fx = cdx - ct.sway * ch * ch;
                let half_w = 0.055 * (1.0 - ch).max(0.0).sqrt();
                if half_w > 0.002 && fx.abs() < half_w {
                    let core = 1.0 - (fx / half_w).abs();
                    let cheat =
                        (core * (1.0 - ch * 0.55) * (0.75 + 0.45 * ct.flicker)).clamp(0.0, 0.92);
                    let fcol = dungeon_flame_ramp(cheat);
                    inner_rgb = lerp_rgb(inner_rgb, fcol, smoothstep(0.08, 0.35, cheat) * 0.85);
                }
            }
        }

        let arch_shadow = smoothstep(0.0, 0.055, arch_ceiling_dist)
            * smoothstep(0.0, 0.015, DUNGEON_ARCH_INNER_HALF_U - abs_du);
        lerp_rgb((0.010, 0.012, 0.022), inner_rgb, 0.35 + 0.65 * arch_shadow)
    } else if is_floor {
        let flag_x = sx * 1.7;
        let fcol_i = flag_x.floor() as i32;
        let fcol_f = flag_x - flag_x.floor();
        let fhash = dungeon_stone_hash(91, fcol_i);
        let seam = smoothstep(0.0, 0.08, fcol_f) * smoothstep(0.0, 0.08, 1.0 - fcol_f);
        let top_edge = smoothstep(DUNGEON_FLOOR_V, DUNGEON_FLOOR_V + 0.04, v);
        let base_albedo = (0.16 + fhash * 0.08) * (0.45 + 0.55 * seam) * (0.70 + 0.30 * top_edge);
        let floor_albedo = (base_albedo * 0.96, base_albedo * 0.94, base_albedo * 1.04);
        let floor_lit = (
            cool_ambient.0 + fire_mid.0 * light_warm * 0.82 + fire_near.0 * light_hot * 0.35,
            cool_ambient.1 + fire_mid.1 * light_warm * 0.82 + fire_near.1 * light_hot * 0.35,
            cool_ambient.2 + fire_mid.2 * light_warm * 0.82 + fire_near.2 * light_hot * 0.35,
        );
        (
            floor_albedo.0 * floor_lit.0,
            floor_albedo.1 * floor_lit.1,
            floor_albedo.2 * floor_lit.2,
        )
    } else {
        let (mut albedo, mut relief) = sample_dungeon_wall_masonry(sx, v, frame.stone_scale);

        if in_arch_voussoir {
            let block_idx = if v < 0.44 {
                let angle_approx = (du_center / DUNGEON_ARCH_OUTER_HALF_U) * 4.5;
                angle_approx.floor() as i32
            } else {
                (v * 7.5).floor() as i32 + 12
            };
            let v_seam = if v < 0.44 {
                let frac = ((du_center / DUNGEON_ARCH_OUTER_HALF_U) * 4.5)
                    .fract()
                    .abs();
                smoothstep(0.0, 0.11, frac) * smoothstep(0.0, 0.11, 1.0 - frac)
            } else {
                let frac = (v * 7.5).fract();
                smoothstep(0.0, 0.12, frac) * smoothstep(0.0, 0.12, 1.0 - frac)
            };
            let vhash = dungeon_stone_hash(47, block_idx);
            let outer_edge = smoothstep(0.0, 0.010, DUNGEON_ARCH_OUTER_HALF_U - abs_du)
                * smoothstep(0.0, 0.035, v - outer_arch_top);
            let inner_bevel = 1.0
                - smoothstep(0.0, 0.022, abs_du - DUNGEON_ARCH_INNER_HALF_U).min(
                    if abs_du < DUNGEON_ARCH_INNER_HALF_U {
                        smoothstep(0.0, 0.06, inner_arch_top - v)
                    } else {
                        1.0
                    },
                );
            let v_luma =
                (0.31 + vhash * 0.13 + inner_bevel * 0.08) * (0.45 + 0.55 * v_seam * outer_edge);
            albedo = (v_luma * 1.04, v_luma * 0.99, v_luma * 0.96);
            relief = 0.95 + inner_bevel * 0.45 + light_dir_bias * 0.18;
        }

        let lit_r = cool_ambient.0
            + fire_mid.0 * light_warm * (0.95 + 0.25 * relief)
            + fire_near.0 * light_hot * 0.55;
        let lit_g = cool_ambient.1
            + fire_mid.1 * light_warm * (0.95 + 0.25 * relief)
            + fire_near.1 * light_hot * 0.55;
        let lit_b = cool_ambient.2
            + fire_mid.2 * light_warm * (0.95 + 0.25 * relief)
            + fire_near.2 * light_hot * 0.55;

        (albedo.0 * lit_r, albedo.1 * lit_g, albedo.2 * lit_b)
    };

    for torch in &frame.torches {
        let dx = sx - torch.sx;
        let abs_dx = dx.abs();
        if abs_dx > 0.75 {
            continue;
        }

        let halo_dv = v - (DUNGEON_TORCH_CUP_V - 0.17);
        let halo_d2 = (dx * 1.10) * (dx * 1.10) + (halo_dv * 1.35) * (halo_dv * 1.35);
        let halo = (0.48 * torch.flicker) / (1.0 + halo_d2 * 14.0);
        rgb = add_rgb(rgb, (1.00, 0.52, 0.12), halo * 0.58);

        if (DUNGEON_TORCH_CUP_V - 0.03..=0.85).contains(&v) && abs_dx < 0.20 {
            let cup_t = ((v - (DUNGEON_TORCH_CUP_V - 0.02)) / 0.12).clamp(0.0, 1.0);
            let cup_half_w = 0.155 - 0.055 * cup_t;
            let in_cup = (DUNGEON_TORCH_CUP_V - 0.02..=DUNGEON_TORCH_CUP_V + 0.10).contains(&v)
                && abs_dx < cup_half_w;
            let in_mount_arm = (DUNGEON_TORCH_CUP_V + 0.08..=DUNGEON_TORCH_CUP_V + 0.15)
                .contains(&v)
                && abs_dx < 0.12;
            let shaft_t = ((v - (DUNGEON_TORCH_CUP_V + 0.10)) / 0.20).clamp(0.0, 1.0);
            let shaft_half_w = 0.062 - 0.024 * shaft_t;
            let in_shaft = v > DUNGEON_TORCH_CUP_V + 0.10 && v <= 0.84 && abs_dx < shaft_half_w;

            if in_cup {
                let rim_glow = smoothstep(0.35, 0.0, cup_t) * (0.75 + 0.25 * torch.flicker);
                let rib = smoothstep(0.04, 0.11, abs_dx) * 0.12;
                let iron_base = (0.11 + rib, 0.095 + rib * 0.8, 0.105 + rib * 0.7);
                let cup_rgb = add_rgb(iron_base, (0.95, 0.44, 0.08), rim_glow * 0.72);
                rgb = lerp_rgb(rgb, cup_rgb, 0.94);
            } else if in_mount_arm {
                let plate_rgb = (0.13, 0.11, 0.11);
                rgb = lerp_rgb(
                    rgb,
                    add_rgb(plate_rgb, (0.45, 0.20, 0.04), 0.22 * torch.flicker),
                    0.88,
                );
            } else if in_shaft {
                let wood_highlight = smoothstep(shaft_half_w, 0.0, abs_dx) * 0.10;
                let shaft_rgb = (
                    0.16 + wood_highlight * 1.1,
                    0.10 + wood_highlight * 0.6,
                    0.07 + wood_highlight * 0.3,
                );
                rgb = lerp_rgb(rgb, shaft_rgb, 0.92);
            }
        }

        if v <= DUNGEON_TORCH_CUP_V + 0.02
            && v >= DUNGEON_TORCH_CUP_V - torch.flame_height - 0.08
            && abs_dx < 0.34
        {
            let h = (DUNGEON_TORCH_CUP_V + 0.01 - v) / torch.flame_height;
            if (0.0..=1.08).contains(&h) {
                let h_clamped = h.clamp(0.0, 1.0);
                let rise_wave = fast_sin(h_clamped * 5.2 - frame.omega_t * 16.0 + torch.phase);
                let sway =
                    h_clamped * h_clamped * (torch.sway_primary + torch.sway_secondary * rise_wave);
                let curl = dungeon_value_noise(dx * 5.5 + torch.phase, v * 8.0 + frame.secs * 2.5)
                    * 0.028
                    * h_clamped;
                let fx = dx - sway - curl;

                let taper = (1.0 - h_clamped).max(0.0);
                let main_w =
                    (0.175 * taper.sqrt() * (0.62 + 0.38 * (1.0 - h_clamped * 0.55))).max(0.004);
                let main_norm = (fx / main_w).abs();
                let main_heat = (1.0 - main_norm * main_norm).max(0.0) * (1.0 - 0.36 * h_clamped);

                let h_l = (DUNGEON_TORCH_CUP_V - v) / torch.lick_left;
                let lick_l_heat = if (0.0..1.0).contains(&h_l) {
                    let l_taper = (1.0 - h_l).sqrt();
                    let lx = dx + 0.072 * (1.0 - h_l * 0.4) - torch.sway_secondary * h_l;
                    let lw = (0.095 * l_taper).max(0.004);
                    (1.0 - (lx / lw) * (lx / lw)).max(0.0) * 0.80 * (1.0 - 0.35 * h_l)
                } else {
                    0.0
                };

                let h_r = (DUNGEON_TORCH_CUP_V - v) / torch.lick_right;
                let lick_r_heat = if (0.0..1.0).contains(&h_r) {
                    let r_taper = (1.0 - h_r).sqrt();
                    let rx = dx - 0.072 * (1.0 - h_r * 0.4) - torch.sway_primary * h_r;
                    let rw = (0.095 * r_taper).max(0.004);
                    (1.0 - (rx / rw) * (rx / rw)).max(0.0) * 0.80 * (1.0 - 0.35 * h_r)
                } else {
                    0.0
                };

                let core_boost =
                    smoothstep(0.46, 0.05, h_clamped) * smoothstep(0.11, 0.0, fx.abs()) * 0.30;
                let heat = (main_heat.max(lick_l_heat).max(lick_r_heat) + core_boost)
                    * (0.86 + 0.22 * torch.flicker);
                if heat > 0.04 {
                    let flame_rgb = dungeon_flame_ramp(heat);
                    let alpha = smoothstep(0.04, 0.32, heat);
                    rgb = lerp_rgb(rgb, flame_rgb, alpha);
                    rgb = add_rgb(rgb, flame_rgb, smoothstep(0.65, 1.0, heat) * 0.22);
                }
            }
        }
    }

    for ember in &frame.embers {
        let edx = sx - ember.sx;
        let edv = v - ember.v;
        if edx.abs() > ember.radius * 2.2 || edv.abs() > ember.radius * 2.2 {
            continue;
        }
        let d2 = edx * edx + edv * edv;
        let r2 = ember.radius * ember.radius;
        if d2 < r2 * 4.5 {
            let glow = 1.0 / (1.0 + (d2 / r2) * 3.8);
            let falloff = smoothstep(r2 * 4.5, 0.0, d2);
            rgb = add_rgb(rgb, ember.rgb, glow * falloff * 0.95);
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Torchlit Dungeon: weathered stone dungeon archway flanked by flickering wall torches, drifting embers, and dynamic warm firelight.
fn render_torchlit_dungeon_pixel(u: f32, v: f32, frame: &TorchlitDungeonFrame) -> (f32, f32, f32) {
    shade_torchlit_dungeon_pixel(u, u * frame.aspect, v, frame)
}

/// Number of drifting out-of-focus twilight bokeh orbs in Rain on Glass.
const RAIN_BOKEH_COUNT: usize = 8;
/// Number of sliding glass raindrop streaks in Rain on Glass.
const RAIN_STREAK_COUNT: usize = 12;
/// Number of expanding surface bokeh ripples in Rain on Glass.
const RAIN_RIPPLE_COUNT: usize = 6;

/// Precomputed bokeh light disc for one Rain on Glass frame.
#[derive(Clone, Copy)]
struct RainBokehOrb {
    /// Horizontal center in aspect-scaled coordinates.
    sx: f32,
    /// Vertical center in normalized `[0, 1]` coordinates.
    v: f32,
    /// Soft outer radius.
    radius: f32,
    /// Peak RGB tint of the orb.
    rgb: (f32, f32, f32),
    /// Current shimmer intensity.
    alpha: f32,
}

/// Precomputed vertical raindrop streak sliding down twilight glass.
#[derive(Clone, Copy)]
struct RainGlassStreak {
    /// Horizontal center in aspect-scaled coordinates.
    sx: f32,
    /// Vertical head position in normalized coordinates.
    head_v: f32,
    /// Visible trail length above the bead head.
    trail_len: f32,
    /// Horizontal half-width of the streak.
    half_w: f32,
    /// Bead brightness multiplier.
    intensity: f32,
}

/// Precomputed expanding bokeh ripple on the Rain on Glass surface.
#[derive(Clone, Copy)]
struct RainGlassRipple {
    /// Horizontal center in aspect-scaled coordinates.
    sx: f32,
    /// Vertical center in normalized coordinates.
    v: f32,
    /// Current ring radius.
    radius: f32,
    /// Fade weight (`0..=1`).
    alpha: f32,
}

/// Stack-only precomputed frame state for `AmbientPreset::RainOnGlass`.
#[derive(Clone, Copy)]
struct RainOnGlassFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Drifting out-of-focus city bokeh orbs.
    bokeh: [RainBokehOrb; RAIN_BOKEH_COUNT],
    /// Sliding raindrop streaks.
    streaks: [RainGlassStreak; RAIN_STREAK_COUNT],
    /// Expanding glass surface ripples.
    ripples: [RainGlassRipple; RAIN_RIPPLE_COUNT],
}

impl RainOnGlassFrame {
    /// Builds deterministic stack-only Rain on Glass state for `phase_ms` and `aspect`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);
        let bokeh_palette = [
            (0.95, 0.62, 0.28),
            (0.32, 0.72, 0.92),
            (0.88, 0.40, 0.56),
            (0.98, 0.80, 0.44),
        ];

        let mut bokeh = [RainBokehOrb {
            sx: 0.0,
            v: 0.0,
            radius: 0.2,
            rgb: (0.0, 0.0, 0.0),
            alpha: 0.0,
        }; RAIN_BOKEH_COUNT];
        for (i, orb) in bokeh.iter_mut().enumerate() {
            let idx = i as u64;
            let base_u = deterministic_unit_f32(101, idx * 3 + 1);
            let base_v = 0.16 + 0.72 * deterministic_unit_f32(101, idx * 3 + 2);
            let speed = 0.015 + 0.018 * deterministic_unit_f32(101, idx * 3 + 3);
            let sx = wrap_positive(base_u * span + secs * speed * span * 0.35, span);
            let pulse = 0.65 + 0.35 * fast_sin(secs * (0.45 + 0.08 * (i as f32)) + (i as f32) * 1.4);
            *orb = RainBokehOrb {
                sx,
                v: base_v + 0.04 * fast_sin(secs * 0.32 + (i as f32) * 0.9),
                radius: 0.24 + 0.16 * deterministic_unit_f32(102, idx),
                rgb: bokeh_palette[i % bokeh_palette.len()],
                alpha: 0.28 * pulse,
            };
        }

        let mut streaks = [RainGlassStreak {
            sx: 0.0,
            head_v: 0.0,
            trail_len: 0.3,
            half_w: 0.03,
            intensity: 0.0,
        }; RAIN_STREAK_COUNT];
        for (i, streak) in streaks.iter_mut().enumerate() {
            let idx = i as u64;
            let u0 = deterministic_unit_f32(201, idx * 4 + 1);
            let phase = deterministic_unit_f32(201, idx * 4 + 2);
            let speed = 0.22 + 0.24 * deterministic_unit_f32(201, idx * 4 + 3);
            let head_v = wrap_positive(phase + secs * speed, 1.55) - 0.15;
            let sway = 0.04 * fast_sin(head_v * 5.0 + (i as f32) * 1.7);
            *streak = RainGlassStreak {
                sx: u0 * span + sway,
                head_v,
                trail_len: 0.28 + 0.28 * deterministic_unit_f32(201, idx * 4 + 4),
                half_w: 0.028 + 0.018 * deterministic_unit_f32(202, idx),
                intensity: 0.55 + 0.35 * deterministic_unit_f32(203, idx),
            };
        }

        let mut ripples = [RainGlassRipple {
            sx: 0.0,
            v: 0.0,
            radius: 0.05,
            alpha: 0.0,
        }; RAIN_RIPPLE_COUNT];
        for (i, ripple) in ripples.iter_mut().enumerate() {
            let idx = i as u64;
            let period = 3.8 + 1.6 * deterministic_unit_f32(301, idx);
            let cycle = wrap_positive(secs / period + deterministic_unit_f32(302, idx), 1.0);
            *ripple = RainGlassRipple {
                sx: (0.08 + 0.84 * deterministic_unit_f32(303, idx)) * span,
                v: 0.18 + 0.64 * deterministic_unit_f32(304, idx),
                radius: 0.04 + cycle * 0.34,
                alpha: (1.0 - cycle) * smoothstep(0.0, 0.14, cycle) * 0.42,
            };
        }

        Self {
            aspect,
            secs,
            bokeh,
            streaks,
            ripples,
        }
    }
}

/// Shades one Rain on Glass pixel using precomputed bokeh, glass streaks, and ripples.
#[inline]
fn shade_rain_on_glass_pixel(u: f32, sx: f32, v: f32, frame: &RainOnGlassFrame) -> (f32, f32, f32) {
    let dusk_wave = 0.5 + 0.5 * fast_sin(u * 3.8 + frame.secs * 0.22);
    let top_rgb = (0.045, 0.075, 0.165);
    let mid_rgb = (0.105 + 0.025 * dusk_wave, 0.120, 0.235);
    let bot_rgb = (0.155, 0.135, 0.225);
    let mut rgb = if v < 0.55 {
        lerp_rgb(top_rgb, mid_rgb, v / 0.55)
    } else {
        lerp_rgb(mid_rgb, bot_rgb, (v - 0.55) / 0.45)
    };

    for orb in &frame.bokeh {
        let dx = sx - orb.sx;
        let dy = v - orb.v;
        let r2 = orb.radius * orb.radius;
        let d2 = dx * dx + dy * dy;
        if d2 < r2 {
            let norm = (d2 / r2).sqrt();
            let soft = smoothstep(1.0, 0.15, norm);
            let rim = smoothstep(0.55, 0.82, norm) * smoothstep(1.0, 0.82, norm);
            rgb = add_rgb(rgb, orb.rgb, (soft * 0.85 + rim * 0.35) * orb.alpha);
        }
    }

    for ripple in &frame.ripples {
        let dx = sx - ripple.sx;
        let dy = v - ripple.v;
        let dist = (dx * dx + dy * dy).sqrt();
        let ring = smoothstep(0.055, 0.0, (dist - ripple.radius).abs());
        if ring > 0.0 {
            rgb = add_rgb(rgb, (0.58, 0.78, 0.96), ring * ripple.alpha);
        }
    }

    for streak in &frame.streaks {
        let dx = (sx - streak.sx).abs();
        if dx < streak.half_w * 2.2 {
            let dv = streak.head_v - v;
            if dv >= -0.06 && dv <= streak.trail_len {
                let x_mask = smoothstep(streak.half_w * 2.0, 0.0, dx);
                let bead = smoothstep(0.065, 0.0, dv.abs()) * x_mask;
                let trail = if dv > 0.0 {
                    (1.0 - dv / streak.trail_len) * smoothstep(streak.half_w * 1.1, 0.0, dx)
                } else {
                    0.0
                };
                rgb = add_rgb(
                    rgb,
                    (0.72, 0.86, 0.98),
                    (bead * 0.65 + trail * 0.32) * streak.intensity,
                );
            }
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Rain on Glass: soft twilight glass streaks and drifting bokeh ripples.
fn render_rain_on_glass_pixel(u: f32, v: f32, frame: &RainOnGlassFrame) -> (f32, f32, f32) {
    shade_rain_on_glass_pixel(u, u * frame.aspect, v, frame)
}

/// Number of slow concentric ripples in Koi Pond.
const KOI_RIPPLE_COUNT: usize = 5;
/// Number of gliding koi fish silhouettes in Koi Pond.
const KOI_FISH_COUNT: usize = 3;
/// Number of drifting lily pads in Koi Pond.
const KOI_PAD_COUNT: usize = 5;

/// Precomputed concentric ripple ring in Koi Pond.
#[derive(Clone, Copy)]
struct KoiRipple {
    /// Horizontal center in aspect-scaled coordinates.
    sx: f32,
    /// Vertical center in normalized coordinates.
    v: f32,
    /// Primary ring radius.
    radius: f32,
    /// Opacity weight (`0..=1`).
    alpha: f32,
}

/// Precomputed swimming koi fish in Koi Pond.
#[derive(Clone, Copy)]
struct KoiFish {
    /// Horizontal center in aspect-scaled coordinates.
    sx: f32,
    /// Vertical center in normalized coordinates.
    v: f32,
    /// Swim direction (`+1.0` right, `-1.0` left).
    dir: f32,
    /// Tail wag phase in radians.
    wag: f32,
    /// Primary koi body RGB color.
    rgb: (f32, f32, f32),
}

/// Precomputed drifting lily pad (and optional lotus blossom) in Koi Pond.
#[derive(Clone, Copy)]
struct KoiLilyPad {
    /// Horizontal center in aspect-scaled coordinates.
    sx: f32,
    /// Vertical center in normalized coordinates.
    v: f32,
    /// Pad disc radius.
    radius: f32,
    /// Whether this pad carries a lotus blossom.
    has_blossom: bool,
}

/// Stack-only precomputed frame state for `AmbientPreset::KoiPond`.
#[derive(Clone, Copy)]
struct KoiPondFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Slow concentric surface ripples.
    ripples: [KoiRipple; KOI_RIPPLE_COUNT],
    /// Gliding subsurface koi fish.
    koi: [KoiFish; KOI_FISH_COUNT],
    /// Drifting emerald lily pads and lotus blossoms.
    pads: [KoiLilyPad; KOI_PAD_COUNT],
}

impl KoiPondFrame {
    /// Builds deterministic stack-only Koi Pond state for `phase_ms` and `aspect`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);

        let mut ripples = [KoiRipple {
            sx: 0.0,
            v: 0.0,
            radius: 0.05,
            alpha: 0.0,
        }; KOI_RIPPLE_COUNT];
        for (i, ripple) in ripples.iter_mut().enumerate() {
            let idx = i as u64;
            let period = 5.2 + 1.8 * deterministic_unit_f32(401, idx);
            let cycle = wrap_positive(secs / period + deterministic_unit_f32(402, idx), 1.0);
            *ripple = KoiRipple {
                sx: (0.10 + 0.80 * deterministic_unit_f32(403, idx)) * span,
                v: 0.20 + 0.60 * deterministic_unit_f32(404, idx),
                radius: 0.05 + cycle * 0.58,
                alpha: (1.0 - cycle) * smoothstep(0.0, 0.12, cycle) * 0.40,
            };
        }

        let koi_specs = [
            (0.18, 0.34, 1.0, 0.24, (0.94, 0.36, 0.14)),
            (0.68, 0.64, -1.0, 0.19, (0.96, 0.74, 0.28)),
            (0.42, 0.50, 1.0, 0.16, (0.92, 0.88, 0.82)),
        ];
        let mut koi = [KoiFish {
            sx: 0.0,
            v: 0.5,
            dir: 1.0,
            wag: 0.0,
            rgb: (0.9, 0.4, 0.2),
        }; KOI_FISH_COUNT];
        let wrap_span = span + 1.2;
        for (i, (u0, v0, dir, speed, rgb)) in koi_specs.iter().enumerate() {
            let sx = wrap_positive(u0 * wrap_span + secs * speed * dir, wrap_span) - 0.6;
            let v = v0 + 0.09 * fast_sin(secs * 0.45 + (i as f32) * 2.1);
            koi[i] = KoiFish {
                sx,
                v,
                dir: *dir,
                wag: secs * 3.2 + (i as f32) * 1.9,
                rgb: *rgb,
            };
        }

        let pad_specs = [
            (0.12, 0.26, 0.20, true),
            (0.35, 0.78, 0.17, false),
            (0.58, 0.24, 0.21, true),
            (0.79, 0.74, 0.18, false),
            (0.92, 0.36, 0.16, true),
        ];
        let mut pads = [KoiLilyPad {
            sx: 0.0,
            v: 0.0,
            radius: 0.18,
            has_blossom: false,
        }; KOI_PAD_COUNT];
        for (i, (u0, v0, radius, has_blossom)) in pad_specs.iter().enumerate() {
            let drift_x = 0.08 * fast_sin(secs * 0.18 + (i as f32) * 1.3);
            let drift_y = 0.04 * fast_cos(secs * 0.22 + (i as f32) * 1.7);
            pads[i] = KoiLilyPad {
                sx: u0 * span + drift_x,
                v: v0 + drift_y,
                radius: *radius,
                has_blossom: *has_blossom,
            };
        }

        Self {
            aspect,
            secs,
            ripples,
            koi,
            pads,
        }
    }
}

/// Shades one Koi Pond pixel with ink-blue water, concentric ripples, koi, and lily pads.
#[inline]
fn shade_koi_pond_pixel(u: f32, sx: f32, v: f32, frame: &KoiPondFrame) -> (f32, f32, f32) {
    let shimmer = 0.5 + 0.5 * fast_sin(sx * 1.6 + v * 3.2 + frame.secs * 0.55)
        * fast_cos(sx * 1.1 - v * 2.4 - frame.secs * 0.42);
    let mut rgb = lerp_rgb((0.025, 0.082, 0.155), (0.055, 0.160, 0.245), v * 0.75 + u * 0.25);
    rgb = add_rgb(rgb, (0.07, 0.18, 0.24), shimmer * 0.22);

    for fish in &frame.koi {
        let dx = (sx - fish.sx) * fish.dir;
        let dy = v - fish.v;
        if dx.abs() < 0.34 && dy.abs() < 0.16 {
            let tail_sway = if dx < 0.0 {
                0.045 * fast_sin(fish.wag + dx * 10.0) * (-dx / 0.34)
            } else {
                0.0
            };
            let adj_dy = dy - tail_sway;
            let body_d2 = (dx / 0.21) * (dx / 0.21) + (adj_dy / 0.072) * (adj_dy / 0.072);
            let body = smoothstep(1.0, 0.35, body_d2);
            let tail = if dx < -0.10 {
                let t_w = 0.03 + (-dx - 0.10) * 0.28;
                smoothstep(t_w, 0.0, adj_dy.abs()) * smoothstep(-0.33, -0.14, dx)
            } else {
                0.0
            };
            let mask = body.max(tail * 0.75);
            if mask > 0.0 {
                rgb = lerp_rgb(rgb, fish.rgb, mask * 0.76);
            }
        }
    }

    for ripple in &frame.ripples {
        let dx = sx - ripple.sx;
        let dy = v - ripple.v;
        let dist = (dx * dx + dy * dy).sqrt();
        let outer = smoothstep(0.042, 0.0, (dist - ripple.radius).abs());
        let inner = smoothstep(0.035, 0.0, (dist - ripple.radius * 0.62).abs()) * 0.55;
        let ring = (outer + inner).min(1.0);
        if ring > 0.0 {
            rgb = add_rgb(rgb, (0.55, 0.84, 0.92), ring * ripple.alpha);
        }
    }

    for pad in &frame.pads {
        let dx = sx - pad.sx;
        let dy = v - pad.v;
        let d2 = dx * dx + dy * dy;
        let r2 = pad.radius * pad.radius;
        if d2 < r2 {
            let notch = dx > 0.0 && dy.abs() < dx * 0.28;
            if !notch {
                let norm = (d2 / r2).sqrt();
                let pad_rgb = lerp_rgb((0.09, 0.33, 0.20), (0.17, 0.48, 0.27), norm);
                rgb = lerp_rgb(rgb, pad_rgb, smoothstep(1.0, 0.82, norm) * 0.92);
                if pad.has_blossom && norm < 0.45 {
                    let petal = smoothstep(0.45, 0.12, norm);
                    let center = smoothstep(0.16, 0.0, norm);
                    rgb = lerp_rgb(rgb, (0.96, 0.72, 0.82), petal * 0.88);
                    rgb = lerp_rgb(rgb, (0.98, 0.84, 0.36), center * 0.92);
                }
            }
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Koi Pond: calm ink-blue pond with slow concentric ripples, gliding koi, and drifting lily pads.
fn render_koi_pond_pixel(u: f32, v: f32, frame: &KoiPondFrame) -> (f32, f32, f32) {
    shade_koi_pond_pixel(u, u * frame.aspect, v, frame)
}

/// Number of drifting golden dust motes in Solar Eclipse.
const ECLIPSE_MOTE_COUNT: usize = 14;
/// Number of faint background stars in Solar Eclipse.
const ECLIPSE_STAR_COUNT: usize = 12;

/// Precomputed drifting golden dust mote in Solar Eclipse.
#[derive(Clone, Copy)]
struct EclipseMote {
    /// Horizontal position in aspect-scaled coordinates.
    sx: f32,
    /// Vertical position in normalized coordinates.
    v: f32,
    /// Glow radius.
    radius: f32,
    /// Brightness scalar.
    alpha: f32,
}

/// Precomputed background star in Solar Eclipse.
#[derive(Clone, Copy)]
struct EclipseStar {
    /// Horizontal position in aspect-scaled coordinates.
    sx: f32,
    /// Vertical position in normalized coordinates.
    v: f32,
    /// Twinkle brightness.
    alpha: f32,
}

/// Stack-only precomputed frame state for `AmbientPreset::SolarEclipse`.
#[derive(Clone, Copy)]
struct SolarEclipseFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Horizontal disc center in aspect-scaled coordinates.
    cx: f32,
    /// Vertical disc center in normalized coordinates.
    cy: f32,
    /// Lunar disc occlusion radius.
    disc_r: f32,
    /// Diamond-ring flare direction unit vector `(cos, sin)`.
    flare_dir: (f32, f32),
    /// Drifting golden dust motes.
    motes: [EclipseMote; ECLIPSE_MOTE_COUNT],
    /// Faint twinkling stars.
    stars: [EclipseStar; ECLIPSE_STAR_COUNT],
}

impl SolarEclipseFrame {
    /// Builds deterministic stack-only Solar Eclipse state for `phase_ms` and `aspect`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);
        let cx = span * 0.50 + 0.12 * fast_sin(secs * 0.16);
        let cy = 0.50 + 0.03 * fast_cos(secs * 0.21);
        let flare_angle = secs * 0.28 + 0.6;

        let mut motes = [EclipseMote {
            sx: 0.0,
            v: 0.0,
            radius: 0.05,
            alpha: 0.0,
        }; ECLIPSE_MOTE_COUNT];
        for (i, mote) in motes.iter_mut().enumerate() {
            let idx = i as u64;
            let u0 = deterministic_unit_f32(501, idx * 3 + 1);
            let v0 = 0.10 + 0.80 * deterministic_unit_f32(501, idx * 3 + 2);
            let speed = 0.035 + 0.045 * deterministic_unit_f32(501, idx * 3 + 3);
            let sx = wrap_positive(u0 * span + secs * speed * span * 0.22, span);
            let v = v0 + 0.06 * fast_sin(secs * 0.55 + (i as f32) * 1.1);
            let shimmer = 0.55 + 0.45 * fast_sin(secs * 1.4 + (i as f32) * 2.3);
            *mote = EclipseMote {
                sx,
                v,
                radius: 0.045 + 0.035 * deterministic_unit_f32(502, idx),
                alpha: 0.52 * shimmer,
            };
        }

        let mut stars = [EclipseStar {
            sx: 0.0,
            v: 0.0,
            alpha: 0.0,
        }; ECLIPSE_STAR_COUNT];
        for (i, star) in stars.iter_mut().enumerate() {
            let idx = i as u64;
            let sx = deterministic_unit_f32(510, idx * 2 + 1) * span;
            let v = 0.08 + 0.84 * deterministic_unit_f32(510, idx * 2 + 2);
            let twinkle = 0.4 + 0.6 * fast_sin(secs * (0.9 + 0.12 * (i as f32)) + (i as f32) * 1.7);
            *star = EclipseStar {
                sx,
                v,
                alpha: 0.45 * twinkle.max(0.0),
            };
        }

        Self {
            aspect,
            secs,
            cx,
            cy,
            disc_r: 0.33,
            flare_dir: (fast_cos(flare_angle), fast_sin(flare_angle)),
            motes,
            stars,
        }
    }
}

/// Shades one Solar Eclipse pixel with dark lunar disc, shimmering golden corona, and dust motes.
#[inline]
fn shade_solar_eclipse_pixel(sx: f32, v: f32, frame: &SolarEclipseFrame) -> (f32, f32, f32) {
    let dx = sx - frame.cx;
    let dy = v - frame.cy;
    let dist = (dx * dx + dy * dy).sqrt();

    let horizon_glow = (1.0 / (1.0 + (dx * dx) * 0.22 + (dy * dy) * 1.8)).clamp(0.0, 1.0);
    let mut rgb = lerp_rgb((0.020, 0.024, 0.058), (0.095, 0.055, 0.110), horizon_glow * 0.75);

    if dist > frame.disc_r * 1.15 {
        for star in &frame.stars {
            let sdx = sx - star.sx;
            let sdy = v - star.v;
            let sd2 = sdx * sdx + sdy * sdy;
            if sd2 < 0.0028 {
                let s = smoothstep(0.0028, 0.0, sd2);
                rgb = add_rgb(rgb, (0.85, 0.88, 1.0), s * star.alpha);
            }
        }
    }

    let inv_d = if dist > 1e-4 { 1.0 / dist } else { 0.0 };
    let nx = dx * inv_d;
    let ny = dy * inv_d;
    let angle = dy.atan2(dx);

    let ray_a = 0.5 + 0.5 * fast_sin(angle * 7.0 + frame.secs * 0.65);
    let ray_b = 0.5 + 0.5 * fast_cos(angle * 11.0 - frame.secs * 0.45);
    let streamer = 0.65 + 0.35 * (ray_a * 0.6 + ray_b * 0.4);
    let outside = (dist - frame.disc_r).max(0.0);

    let outer_corona = (1.0 / (1.0 + outside * 3.4 * outside * 3.4)) * streamer;
    let inner_rim = smoothstep(0.09, 0.0, (dist - frame.disc_r).abs());
    let diamond = (nx * frame.flare_dir.0 + ny * frame.flare_dir.1).max(0.0);
    let diamond_glow = diamond * diamond * diamond * smoothstep(0.18, 0.0, (dist - frame.disc_r).abs());

    rgb = add_rgb(rgb, (0.88, 0.46, 0.12), outer_corona * 0.72);
    rgb = add_rgb(rgb, (1.0, 0.82, 0.38), inner_rim * 0.92);
    rgb = add_rgb(rgb, (1.0, 0.96, 0.82), diamond_glow * 0.85);

    if dist < frame.disc_r {
        let edge_soft = smoothstep(frame.disc_r, frame.disc_r - 0.035, dist);
        let disc_rgb = (0.015, 0.015, 0.030);
        rgb = lerp_rgb(rgb, disc_rgb, edge_soft);
    }

    for mote in &frame.motes {
        let mdx = sx - mote.sx;
        let mdy = v - mote.v;
        let r2 = mote.radius * mote.radius;
        let md2 = mdx * mdx + mdy * mdy;
        if md2 < r2 {
            let g = smoothstep(r2, 0.0, md2);
            rgb = add_rgb(rgb, (1.0, 0.80, 0.42), g * mote.alpha);
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Solar Eclipse: dark disc with shimmering golden corona and drifting dust motes.
fn render_solar_eclipse_pixel(u: f32, v: f32, frame: &SolarEclipseFrame) -> (f32, f32, f32) {
    shade_solar_eclipse_pixel(u * frame.aspect, v, frame)
}

/// Number of horizontal neon traffic streaks in Neon Skyline.
const NEON_TRAFFIC_COUNT: usize = 6;
/// Number of slanted foreground rain streaks in Neon Skyline.
const NEON_RAIN_COUNT: usize = 14;

/// Precomputed street-level traffic light streak in Neon Skyline.
#[derive(Clone, Copy)]
struct NeonTrafficStreak {
    /// Horizontal center in aspect-scaled coordinates.
    sx: f32,
    /// Vertical lane position in normalized coordinates.
    v: f32,
    /// Horizontal half-length of the streak.
    half_len: f32,
    /// Streak RGB color.
    rgb: (f32, f32, f32),
}

/// Precomputed slanted rain streak in Neon Skyline.
#[derive(Clone, Copy)]
struct NeonRainDrop {
    /// Horizontal anchor in aspect-scaled coordinates.
    sx: f32,
    /// Vertical head coordinate in normalized coordinates.
    v: f32,
    /// Vertical streak length.
    len: f32,
    /// Brightness scalar.
    alpha: f32,
}

/// Stack-only precomputed frame state for `AmbientPreset::NeonSkyline`.
#[derive(Clone, Copy)]
struct NeonSkylineFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Far skyline parallax scroll offset.
    far_scroll: f32,
    /// Near skyline parallax scroll offset.
    near_scroll: f32,
    /// Street-level neon traffic light streaks.
    traffic: [NeonTrafficStreak; NEON_TRAFFIC_COUNT],
    /// Slanted foreground rain drops.
    rain: [NeonRainDrop; NEON_RAIN_COUNT],
}

impl NeonSkylineFrame {
    /// Builds deterministic stack-only Neon Skyline state for `phase_ms` and `aspect`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);
        let wrap_span = span + 1.0;

        let mut traffic = [NeonTrafficStreak {
            sx: 0.0,
            v: 0.88,
            half_len: 0.2,
            rgb: (0.2, 0.9, 1.0),
        }; NEON_TRAFFIC_COUNT];
        for (i, streak) in traffic.iter_mut().enumerate() {
            let idx = i as u64;
            let right_bound = i % 2 == 0;
            let dir = if right_bound { 1.0 } else { -1.0 };
            let speed = 0.75 + 0.55 * deterministic_unit_f32(601, idx);
            let start = deterministic_unit_f32(602, idx) * wrap_span;
            *streak = NeonTrafficStreak {
                sx: wrap_positive(start + secs * speed * dir, wrap_span) - 0.5,
                v: if right_bound { 0.86 } else { 0.92 },
                half_len: 0.16 + 0.14 * deterministic_unit_f32(603, idx),
                rgb: if right_bound {
                    (0.28, 0.92, 1.0)
                } else {
                    (1.0, 0.22, 0.52)
                },
            };
        }

        let mut rain = [NeonRainDrop {
            sx: 0.0,
            v: 0.0,
            len: 0.2,
            alpha: 0.3,
        }; NEON_RAIN_COUNT];
        for (i, drop) in rain.iter_mut().enumerate() {
            let idx = i as u64;
            let speed = 1.15 + 0.85 * deterministic_unit_f32(610, idx);
            let phase = deterministic_unit_f32(611, idx);
            let v = wrap_positive(phase + secs * speed, 1.4) - 0.2;
            let sx = wrap_positive(
                deterministic_unit_f32(612, idx) * span - v * 0.22,
                span,
            );
            *drop = NeonRainDrop {
                sx,
                v,
                len: 0.18 + 0.12 * deterministic_unit_f32(613, idx),
                alpha: 0.25 + 0.20 * deterministic_unit_f32(614, idx),
            };
        }

        Self {
            aspect,
            secs,
            far_scroll: secs * 0.14,
            near_scroll: secs * 0.30,
            traffic,
            rain,
        }
    }
}

/// Shades one Neon Skyline pixel with parallax towers, blinking windows, traffic streaks, and rain.
#[inline]
fn shade_neon_skyline_pixel(sx: f32, v: f32, frame: &NeonSkylineFrame) -> (f32, f32, f32) {
    let sky_top = (0.035, 0.025, 0.105);
    let sky_mid = (0.125, 0.045, 0.215);
    let sky_hor = (0.260, 0.075, 0.275);
    let mut rgb = if v < 0.55 {
        lerp_rgb(sky_top, sky_mid, v / 0.55)
    } else {
        lerp_rgb(sky_mid, sky_hor, ((v - 0.55) / 0.30).clamp(0.0, 1.0))
    };

    let far_x = sx + frame.far_scroll;
    let far_col = (far_x / 0.42).floor() as i64;
    let far_seed = (far_col.rem_euclid(128)) as u64;
    let far_roof = 0.24 + 0.42 * deterministic_unit_f32(620, far_seed);
    if v >= far_roof && v < 0.83 {
        rgb = (0.075, 0.050, 0.155);
        let local_x = wrap_positive(far_x, 0.42) / 0.42;
        if local_x > 0.18 && local_x < 0.82 && ((v * 20.0) as i32) % 2 == 0 {
            let win_hash = deterministic_unit_f32(621, far_seed * 17 + ((v * 20.0) as u64));
            if win_hash > 0.62 {
                rgb = add_rgb(rgb, (0.35, 0.62, 0.85), 0.35);
            }
        }
    }

    let near_x = sx + frame.near_scroll;
    let near_col = (near_x / 0.52).floor() as i64;
    let near_seed = (near_col.rem_euclid(128)) as u64;
    let near_roof = 0.18 + 0.46 * deterministic_unit_f32(630, near_seed);
    let local_nx = wrap_positive(near_x, 0.52) / 0.52;
    if v < near_roof
        && v >= near_roof - 0.11
        && (local_nx - 0.5).abs() < 0.045
        && deterministic_unit_f32(631, near_seed) > 0.55
    {
        let blink = 0.5 + 0.5 * fast_sin(frame.secs * 4.0 + (near_seed as f32));
        rgb = add_rgb(rgb, (1.0, 0.18, 0.34), blink * 0.85);
    }
    if v >= near_roof && v < 0.83 {
        rgb = (0.032, 0.028, 0.068);
        let gx = (local_nx * 4.0).floor() as u64;
        let gy = ((v - near_roof) * 18.0).floor() as u64;
        let in_cell_x = (local_nx * 4.0).fract();
        let in_cell_y = ((v - near_roof) * 18.0).fract();
        if local_nx > 0.10
            && local_nx < 0.90
            && in_cell_x > 0.22
            && in_cell_x < 0.78
            && in_cell_y > 0.22
            && in_cell_y < 0.78
        {
            let w_hash = deterministic_unit_f32(632, near_seed * 31 + gx * 7 + gy);
            if w_hash > 0.54 {
                let flicker = 0.65 + 0.35 * fast_sin(frame.secs * 1.8 + w_hash * TAU);
                let win_rgb = if w_hash > 0.84 {
                    (1.0, 0.28, 0.72)
                } else if w_hash > 0.68 {
                    (0.22, 0.92, 0.98)
                } else {
                    (1.0, 0.78, 0.32)
                };
                rgb = lerp_rgb(rgb, win_rgb, flicker * 0.85);
            }
        }
    }

    if v >= 0.83 {
        let street_t = ((v - 0.83) / 0.17).clamp(0.0, 1.0);
        rgb = lerp_rgb((0.055, 0.035, 0.105), (0.025, 0.020, 0.055), street_t);
        for streak in &frame.traffic {
            let dx = (sx - streak.sx).abs();
            let dy = (v - streak.v).abs();
            if dx < streak.half_len && dy < 0.065 {
                let x_fall = 1.0 - dx / streak.half_len;
                let y_fall = smoothstep(0.065, 0.0, dy);
                rgb = add_rgb(rgb, streak.rgb, x_fall * y_fall * 0.95);
            }
        }
    }

    for drop in &frame.rain {
        let dv = drop.v - v;
        if dv >= 0.0 && dv <= drop.len {
            let slant_x = drop.sx + dv * 0.22;
            let dx = (sx - slant_x).abs();
            if dx < 0.026 {
                let m = smoothstep(0.026, 0.0, dx) * (1.0 - dv / drop.len);
                rgb = add_rgb(rgb, (0.58, 0.86, 1.0), m * drop.alpha);
            }
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Neon Skyline: parallax skyline silhouettes, blinking windows, traffic streaks, and rain.
fn render_neon_skyline_pixel(u: f32, v: f32, frame: &NeonSkylineFrame) -> (f32, f32, f32) {
    shade_neon_skyline_pixel(u * frame.aspect, v, frame)
}

/// Number of twinkling night stars in Campfire Night.
const CAMPFIRE_STAR_COUNT: usize = 16;
/// Number of rising embers in Campfire Night.
const CAMPFIRE_EMBER_COUNT: usize = 12;
/// Number of meandering forest fireflies in Campfire Night.
const CAMPFIRE_FIREFLY_COUNT: usize = 8;

/// Precomputed twinkling star in Campfire Night.
#[derive(Clone, Copy)]
struct CampfireStar {
    /// Horizontal position in aspect-scaled coordinates.
    sx: f32,
    /// Vertical position in normalized coordinates.
    v: f32,
    /// Twinkle intensity.
    alpha: f32,
}

/// Precomputed rising ember particle in Campfire Night.
#[derive(Clone, Copy)]
struct CampfireEmber {
    /// Horizontal position in aspect-scaled coordinates.
    sx: f32,
    /// Vertical position in normalized coordinates.
    v: f32,
    /// Glow radius.
    radius: f32,
    /// Ember color cooling from yellow-orange to deep red as it rises.
    rgb: (f32, f32, f32),
    /// Fade scalar.
    alpha: f32,
}

/// Precomputed meandering firefly in Campfire Night.
#[derive(Clone, Copy)]
struct CampfireFirefly {
    /// Horizontal position in aspect-scaled coordinates.
    sx: f32,
    /// Vertical position in normalized coordinates.
    v: f32,
    /// Pulse intensity.
    alpha: f32,
}

/// Stack-only precomputed frame state for `AmbientPreset::CampfireNight`.
#[derive(Clone, Copy)]
struct CampfireNightFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Horizontal center of the campfire in aspect-scaled coordinates.
    fire_sx: f32,
    /// Flickering firelight scalar (`0.82..=1.18`).
    flicker: f32,
    /// Twinkling night stars.
    stars: [CampfireStar; CAMPFIRE_STAR_COUNT],
    /// Rising campfire embers.
    embers: [CampfireEmber; CAMPFIRE_EMBER_COUNT],
    /// Meandering forest fireflies.
    fireflies: [CampfireFirefly; CAMPFIRE_FIREFLY_COUNT],
}

impl CampfireNightFrame {
    /// Builds deterministic stack-only Campfire Night state for `phase_ms` and `aspect`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);
        let fire_sx = span * 0.50;
        let flicker = 1.0
            + 0.11 * fast_sin(secs * 7.3)
            + 0.07 * fast_cos(secs * 12.7 + 1.1);

        let mut stars = [CampfireStar {
            sx: 0.0,
            v: 0.0,
            alpha: 0.0,
        }; CAMPFIRE_STAR_COUNT];
        for (i, star) in stars.iter_mut().enumerate() {
            let idx = i as u64;
            let sx = deterministic_unit_f32(701, idx * 2 + 1) * span;
            let v = 0.06 + 0.44 * deterministic_unit_f32(701, idx * 2 + 2);
            let twinkle = 0.45 + 0.55 * fast_sin(secs * (1.2 + 0.15 * (i as f32)) + (i as f32) * 2.1);
            *star = CampfireStar {
                sx,
                v,
                alpha: 0.65 * twinkle.max(0.0),
            };
        }

        let mut embers = [CampfireEmber {
            sx: 0.0,
            v: 0.0,
            radius: 0.04,
            rgb: (1.0, 0.5, 0.1),
            alpha: 0.0,
        }; CAMPFIRE_EMBER_COUNT];
        for (i, ember) in embers.iter_mut().enumerate() {
            let idx = i as u64;
            let period = 1.9 + 1.4 * deterministic_unit_f32(710, idx);
            let life = wrap_positive(secs / period + deterministic_unit_f32(711, idx), 1.0);
            let spread = (deterministic_unit_f32(712, idx) - 0.5) * 0.46;
            let wind = 0.16 * fast_sin(life * 5.2 + (i as f32) * 1.4) + life * 0.14;
            let sx = fire_sx + spread * (0.4 + life * 1.2) + wind;
            let v = 0.84 - life * 0.78;
            let rgb = lerp_rgb((1.0, 0.88, 0.35), (0.95, 0.24, 0.06), life);
            *ember = CampfireEmber {
                sx,
                v,
                radius: 0.038 + 0.018 * (1.0 - life),
                rgb,
                alpha: (1.0 - life) * smoothstep(0.0, 0.12, life),
            };
        }

        let mut fireflies = [CampfireFirefly {
            sx: 0.0,
            v: 0.0,
            alpha: 0.0,
        }; CAMPFIRE_FIREFLY_COUNT];
        for (i, fly) in fireflies.iter_mut().enumerate() {
            let idx = i as u64;
            let left_side = i % 2 == 0;
            let base_u = if left_side {
                0.06 + 0.30 * deterministic_unit_f32(720, idx)
            } else {
                0.64 + 0.30 * deterministic_unit_f32(720, idx)
            };
            let base_v = 0.34 + 0.46 * deterministic_unit_f32(721, idx);
            let sx = base_u * span + 0.16 * fast_sin(secs * 0.7 + (i as f32) * 1.8);
            let v = base_v + 0.08 * fast_cos(secs * 0.9 + (i as f32) * 1.3);
            let pulse = 0.5 + 0.5 * fast_sin(secs * 2.1 + (i as f32) * 2.4);
            *fly = CampfireFirefly {
                sx,
                v,
                alpha: 0.82 * pulse * pulse,
            };
        }

        Self {
            aspect,
            secs,
            fire_sx,
            flicker,
            stars,
            embers,
            fireflies,
        }
    }
}

/// Shades one Campfire Night pixel with pine silhouettes, flickering firelight, embers, and fireflies.
#[inline]
fn shade_campfire_night_pixel(sx: f32, v: f32, frame: &CampfireNightFrame) -> (f32, f32, f32) {
    let mut rgb = lerp_rgb((0.018, 0.026, 0.072), (0.055, 0.064, 0.135), v);

    let dx_fire = sx - frame.fire_sx;
    let dy_fire = v - 0.84;
    let fire_d2 = dx_fire * dx_fire * 0.35 + dy_fire * dy_fire * 1.25;
    let fire_glow = (1.0 / (1.0 + fire_d2 * 1.9)) * frame.flicker;
    rgb = add_rgb(rgb, (0.58, 0.24, 0.06), fire_glow * 0.55);

    if v < 0.58 {
        for star in &frame.stars {
            let sdx = sx - star.sx;
            let sdy = v - star.v;
            let sd2 = sdx * sdx + sdy * sdy;
            if sd2 < 0.0026 {
                let s = smoothstep(0.0026, 0.0, sd2);
                rgb = add_rgb(rgb, (0.86, 0.90, 1.0), s * star.alpha);
            }
        }
    }

    let clearing_dist = (sx - frame.fire_sx).abs();
    let pine_period = 0.46;
    let pine_cell = (sx / pine_period).floor() as i64;
    let pine_local = wrap_positive(sx, pine_period) / pine_period - 0.5;
    let pine_h = 0.24 + 0.22 * deterministic_unit_f32(730, (pine_cell.rem_euclid(64)) as u64);
    let clearing_factor = smoothstep(0.55, 1.35, clearing_dist);
    let tree_top = 0.86 - (pine_h * (0.38 + 0.62 * clearing_factor)) * (1.0 - pine_local.abs() * 1.85).max(0.0);
    if v >= tree_top && v < 0.88 {
        let rim = smoothstep(1.8, 0.45, clearing_dist) * frame.flicker;
        rgb = lerp_rgb((0.020, 0.032, 0.035), (0.14, 0.08, 0.04), rim * 0.65);
    }

    if v >= 0.86 {
        let ground_warm = smoothstep(2.2, 0.0, clearing_dist) * frame.flicker;
        rgb = lerp_rgb((0.025, 0.028, 0.038), (0.28, 0.13, 0.05), ground_warm * 0.85);
    }

    if dx_fire.abs() < 0.34 && v > 0.28 {
        if (0.82..=0.92).contains(&v) && dx_fire.abs() < 0.24 {
            rgb = lerp_rgb(rgb, (0.14, 0.06, 0.03), 0.85);
        }
        let flame_h = 0.44 * frame.flicker;
        let sway = 0.045 * fast_sin(frame.secs * 9.5 + (0.86 - v) * 8.0);
        let rel_y = ((0.86 - v) / flame_h).clamp(0.0, 1.2);
        let half_w = 0.22 * (1.0 - rel_y * 0.82).max(0.0);
        let fdx = (dx_fire - sway * rel_y).abs();
        if v <= 0.87 && rel_y <= 1.0 && half_w > 0.001 && fdx < half_w {
            let core = 1.0 - (fdx / half_w);
            let hot = (core * (1.0 - rel_y * 0.65)).clamp(0.0, 1.0);
            let flame_rgb = if hot > 0.62 {
                (1.0, 0.94, 0.62)
            } else if hot > 0.32 {
                (1.0, 0.56, 0.12)
            } else {
                (0.88, 0.20, 0.04)
            };
            rgb = lerp_rgb(rgb, flame_rgb, smoothstep(0.0, 0.25, core));
        }
    }

    for ember in &frame.embers {
        let edx = sx - ember.sx;
        let edy = v - ember.v;
        let r2 = ember.radius * ember.radius;
        let ed2 = edx * edx + edy * edy;
        if ed2 < r2 * 2.5 {
            let g = smoothstep(r2 * 2.5, 0.0, ed2);
            rgb = add_rgb(rgb, ember.rgb, g * ember.alpha);
        }
    }

    for fly in &frame.fireflies {
        let fdx = sx - fly.sx;
        let fdy = v - fly.v;
        let fd2 = fdx * fdx + fdy * fdy;
        if fd2 < 0.0055 {
            let g = smoothstep(0.0055, 0.0, fd2);
            rgb = add_rgb(rgb, (0.78, 0.96, 0.34), g * fly.alpha);
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Campfire Night: silhouetted pines, flickering firelight, rising embers, and fireflies under stars.
fn render_campfire_night_pixel(u: f32, v: f32, frame: &CampfireNightFrame) -> (f32, f32, f32) {
    shade_campfire_night_pixel(u * frame.aspect, v, frame)
}

/// Width of the bit-packed toroidal Game of Life grid matching the 160px strip.
const GOL_W: usize = AMBIENT_FRAME_WIDTH;
/// Height of the bit-packed toroidal Game of Life grid matching the 18px strip.
const GOL_H: usize = AMBIENT_FRAME_HEIGHT;
/// Bitmask keeping only the valid 32 bits (`128..160`) in the third 64-bit word of each Game of Life row.
const GOL_TOP_MASK: u64 = 0xFFFF_FFFF;

/// One 160-cell Game of Life row packed into three 64-bit words.
type GolRow = [u64; 3];

/// Shifts a 160-bit toroidal row left by 1 cell (`x -> (x + 1) % 160`).
#[inline]
fn gol_shl1(row: GolRow) -> GolRow {
    let wrap = (row[2] >> 31) & 1;
    let w0 = (row[0] << 1) | wrap;
    let w1 = (row[1] << 1) | (row[0] >> 63);
    let w2 = ((row[2] << 1) | (row[1] >> 63)) & GOL_TOP_MASK;
    [w0, w1, w2]
}

/// Shifts a 160-bit toroidal row right by 1 cell (`x -> (x + 159) % 160`).
#[inline]
fn gol_shr1(row: GolRow) -> GolRow {
    let wrap = (row[0] & 1) << 31;
    let w0 = (row[0] >> 1) | ((row[1] & 1) << 63);
    let w1 = (row[1] >> 1) | ((row[2] & 1) << 63);
    let w2 = ((row[2] >> 1) | wrap) & GOL_TOP_MASK;
    [w0, w1, w2]
}

/// Sets a single cell `(x, y)` on a 160x18 toroidal Game of Life bit-grid.
#[inline]
fn gol_set(grid: &mut [GolRow; GOL_H], x: usize, y: usize) {
    let cx = x % GOL_W;
    let cy = y % GOL_H;
    grid[cy][cx / 64] |= 1u64 << (cx % 64);
}

/// Tests whether cell `(x, y)` is set on a 160x18 Game of Life bit-grid.
#[inline]
fn gol_get(grid: &[GolRow; GOL_H], x: usize, y: usize) -> bool {
    let cx = x % GOL_W;
    let cy = y % GOL_H;
    ((grid[cy][cx / 64] >> (cx % 64)) & 1) != 0
}

/// Counts total live cells across the 160x18 bit-grid.
fn gol_population(grid: &[GolRow; GOL_H]) -> u32 {
    let mut total = 0u32;
    for row in grid {
        total += row[0].count_ones() + row[1].count_ones() + (row[2] & GOL_TOP_MASK).count_ones();
    }
    total
}

/// Seeds a deterministic mix of gliders, R-pentominoes, and spaceships across the 160x18 strip.
fn gol_seed_epoch(grid: &mut [GolRow; GOL_H], seed: u64) {
    const R_PENTOMINO: [(usize, usize); 5] = [(1, 0), (2, 0), (0, 1), (1, 1), (1, 2)];
    const GLIDER: [(usize, usize); 5] = [(1, 0), (2, 1), (0, 2), (1, 2), (2, 2)];
    const LWSS: [(usize, usize); 9] = [
        (1, 0),
        (4, 0),
        (0, 1),
        (0, 2),
        (4, 2),
        (0, 3),
        (1, 3),
        (2, 3),
        (3, 3),
    ];

    for cluster in 0..10u64 {
        let bx = ((cluster * 16) as usize + (deterministic_unit_f32(seed, cluster * 3 + 1) * 10.0) as usize) % GOL_W;
        let by = (deterministic_unit_f32(seed, cluster * 3 + 2) * 14.0) as usize;
        let kind = cluster % 3;
        if kind == 0 {
            for (dx, dy) in R_PENTOMINO {
                gol_set(grid, bx + dx, by + dy);
            }
        } else if kind == 1 {
            for (dx, dy) in GLIDER {
                gol_set(grid, bx + dx, by + dy);
            }
        } else {
            for (dx, dy) in LWSS {
                gol_set(grid, bx + dx, by + dy);
            }
        }
    }
}

/// Advances Conway's Game of Life by one toroidal generation using bit-parallel full adders.
fn gol_step(cur: &[GolRow; GOL_H], next: &mut [GolRow; GOL_H]) {
    for y in 0..GOL_H {
        let up = cur[(y + GOL_H - 1) % GOL_H];
        let mid = cur[y];
        let dn = cur[(y + 1) % GOL_H];

        let up_l = gol_shl1(up);
        let up_r = gol_shr1(up);
        let mid_l = gol_shl1(mid);
        let mid_r = gol_shr1(mid);
        let dn_l = gol_shl1(dn);
        let dn_r = gol_shr1(dn);

        for w in 0..3 {
            let mut s0 = 0u64;
            let mut s1 = 0u64;
            let mut s2 = 0u64;
            for n in [
                up_l[w], up[w], up_r[w], mid_l[w], mid_r[w], dn_l[w], dn[w], dn_r[w],
            ] {
                let c0 = s0 & n;
                s0 ^= n;
                let c1 = s1 & c0;
                s1 ^= c0;
                s2 ^= c1;
            }
            let eq3 = !s2 & s1 & s0;
            let eq2 = !s2 & s1 & !s0;
            let mask = if w == 2 { GOL_TOP_MASK } else { u64::MAX };
            next[y][w] = (eq3 | (eq2 & mid[w])) & mask;
        }
    }
}

/// Stack-only precomputed frame state for `AmbientPreset::GameOfLife`.
#[derive(Clone, Copy)]
struct GameOfLifeFrame {
    /// Current live cell bit-grid.
    alive: [GolRow; GOL_H],
    /// Previous generation live bit-grid used for fading afterglow.
    prev_alive: [GolRow; GOL_H],
    /// Cells alive for at least 2 generations.
    age1: [GolRow; GOL_H],
    /// Cells alive for at least 3 generations.
    age2: [GolRow; GOL_H],
    /// Subtle phase shimmer for background grid lines.
    shimmer: f32,
}

impl GameOfLifeFrame {
    /// Builds deterministic stack-only Conway's Game of Life state for `phase_ms`.
    fn new(phase_ms: u64) -> Self {
        let wrapped = phase_ms % PHASE_WRAP_MS;
        let gen_index = wrapped / 140;
        let epoch = gen_index / 24;
        let steps = (gen_index % 24) as usize + 6;

        let mut alive = [[0u64; 3]; GOL_H];
        let mut next = [[0u64; 3]; GOL_H];
        let mut prev_alive = [[0u64; 3]; GOL_H];
        let mut age1 = [[0u64; 3]; GOL_H];
        let mut age2 = [[0u64; 3]; GOL_H];

        gol_seed_epoch(&mut alive, 901 + epoch.wrapping_mul(37));

        for step in 0..steps {
            prev_alive = alive;
            gol_step(&alive, &mut next);
            if gol_population(&next) < 40 {
                gol_seed_epoch(&mut next, 1_307 + epoch.wrapping_mul(53) + step as u64);
            }
            for y in 0..GOL_H {
                for w in 0..3 {
                    let stayed = alive[y][w] & next[y][w];
                    let next_age2 = (age2[y][w] | age1[y][w]) & stayed;
                    age1[y][w] = stayed;
                    age2[y][w] = next_age2;
                }
            }
            alive = next;
        }

        Self {
            alive,
            prev_alive,
            age1,
            age2,
            shimmer: (wrapped as f32) * 0.001,
        }
    }
}

/// Shades one Game of Life pixel with age-colored cells, neighbor halo, and fading afterglow.
#[inline]
fn shade_game_of_life_pixel(u: f32, v: f32, frame: &GameOfLifeFrame) -> (f32, f32, f32) {
    let gx = ((u * (GOL_W as f32)) as usize).min(GOL_W - 1);
    let gy = ((v * (GOL_H as f32)) as usize).min(GOL_H - 1);

    let bg_wave = 0.5 + 0.5 * fast_sin(u * 6.0 + frame.shimmer * 0.6);
    let mut rgb = lerp_rgb((0.020, 0.032, 0.068), (0.042, 0.058, 0.115), v * 0.7 + bg_wave * 0.3);

    if gol_get(&frame.alive, gx, gy) {
        let cell_rgb = if gol_get(&frame.age2, gx, gy) {
            (0.95, 0.62, 0.24)
        } else if gol_get(&frame.age1, gx, gy) {
            (0.18, 0.88, 0.68)
        } else {
            (0.58, 0.96, 1.0)
        };
        rgb = lerp_rgb(rgb, cell_rgb, 0.94);
    } else {
        let mut halo = 0.0f32;
        if gol_get(&frame.prev_alive, gx, gy) {
            rgb = add_rgb(rgb, (0.28, 0.16, 0.52), 0.55);
        }
        if gol_get(&frame.alive, (gx + GOL_W - 1) % GOL_W, gy) {
            halo += 0.22;
        }
        if gol_get(&frame.alive, (gx + 1) % GOL_W, gy) {
            halo += 0.22;
        }
        if gol_get(&frame.alive, gx, (gy + GOL_H - 1) % GOL_H) {
            halo += 0.18;
        }
        if gol_get(&frame.alive, gx, (gy + 1) % GOL_H) {
            halo += 0.18;
        }
        if halo > 0.0 {
            rgb = add_rgb(rgb, (0.14, 0.52, 0.64), halo.min(0.60));
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Number of steering boids simulated in `AmbientPreset::BoidsFlock`.
const BOID_COUNT: usize = 14;
/// Number of trail positions recorded per boid (index `0` is the head).
const BOID_TRAIL_LEN: usize = 4;

/// Single boid with trail history and color tint.
#[derive(Clone, Copy)]
struct BoidState {
    /// Recent positions `(sx, v)` from head `[0]` to oldest tail `[BOID_TRAIL_LEN - 1]`.
    trail: [(f32, f32); BOID_TRAIL_LEN],
    /// Accent RGB tint for this boid.
    rgb: (f32, f32, f32),
}

/// Stack-only precomputed frame state for `AmbientPreset::BoidsFlock`.
#[derive(Clone, Copy)]
struct BoidsFlockFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Simulated boids with soft trail histories.
    boids: [BoidState; BOID_COUNT],
}

impl BoidsFlockFrame {
    /// Builds deterministic stack-only Boids Flock state via continuous steering integration.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);
        let t0 = secs - 1.2;

        let mut pos = [(0.0f32, 0.5f32); BOID_COUNT];
        let mut vel = [(0.8f32, 0.0f32); BOID_COUNT];
        let mut trails = [[(0.0f32, 0.5f32); BOID_TRAIL_LEN]; BOID_COUNT];

        for i in 0..BOID_COUNT {
            let fi = i as f32;
            let flock_group = (i % 2) as f32;
            let base_x = wrap_positive(
                t0 * (0.95 + 0.18 * flock_group) + fi * (span / (BOID_COUNT as f32)) * 0.85
                    + 0.35 * fast_sin(t0 * 0.45 + fi * 0.7),
                span,
            );
            let base_y = (0.50 + 0.28 * fast_sin(t0 * 0.62 + fi * 0.55 + flock_group * 1.9))
                .clamp(0.14, 0.86);
            pos[i] = (base_x, base_y);
            vel[i] = (
                0.95 + 0.18 * flock_group,
                0.22 * fast_cos(t0 * 0.62 + fi * 0.55),
            );
            for slot in &mut trails[i] {
                *slot = pos[i];
            }
        }

        let dt = 0.10f32;
        for step in 0..12usize {
            let sim_t = t0 + (step as f32) * dt;
            let mut next_vel = vel;
            for i in 0..BOID_COUNT {
                let (px, py) = pos[i];
                let mut sep_x = 0.0f32;
                let mut sep_y = 0.0f32;
                let mut ali_x = 0.0f32;
                let mut ali_y = 0.0f32;
                let mut coh_x = 0.0f32;
                let mut coh_y = 0.0f32;
                let mut neighbors = 0.0f32;

                for j in 0..BOID_COUNT {
                    if i == j {
                        continue;
                    }
                    let mut dx = pos[j].0 - px;
                    if dx > span * 0.5 {
                        dx -= span;
                    } else if dx < -span * 0.5 {
                        dx += span;
                    }
                    let dy = pos[j].1 - py;
                    let d2 = dx * dx + dy * dy;
                    if d2 < 1.15 && d2 > 0.0001 {
                        neighbors += 1.0;
                        ali_x += vel[j].0;
                        ali_y += vel[j].1;
                        coh_x += dx;
                        coh_y += dy;
                        if d2 < 0.14 {
                            let push = (0.14 - d2) / (d2 + 0.02);
                            sep_x -= dx * push;
                            sep_y -= dy * push;
                        }
                    }
                }

                let mut ax = 0.18 * fast_cos(sim_t * 0.5 + (i as f32) * 0.3);
                let mut ay = 0.26 * fast_sin(sim_t * 0.7 + px * 0.6);
                if neighbors > 0.0 {
                    let inv = 1.0 / neighbors;
                    ax += sep_x * 0.85 + (ali_x * inv - vel[i].0) * 0.55 + (coh_x * inv) * 0.45;
                    ay += sep_y * 0.85 + (ali_y * inv - vel[i].1) * 0.55 + (coh_y * inv) * 0.45;
                }
                if py < 0.20 {
                    ay += (0.20 - py) * 4.5;
                } else if py > 0.80 {
                    ay -= (py - 0.80) * 4.5;
                }

                let mut vx = vel[i].0 + ax * dt;
                let mut vy = vel[i].1 + ay * dt;
                let speed = (vx * vx + vy * vy).sqrt().max(0.001);
                let target_speed = speed.clamp(0.75, 1.45);
                vx = (vx / speed) * target_speed;
                vy = (vy / speed) * target_speed;
                next_vel[i] = (vx, vy);
            }
            vel = next_vel;
            for i in 0..BOID_COUNT {
                pos[i].0 = wrap_positive(pos[i].0 + vel[i].0 * dt, span);
                pos[i].1 = (pos[i].1 + vel[i].1 * dt).clamp(0.08, 0.92);
                if step >= 8 {
                    for s in (1..BOID_TRAIL_LEN).rev() {
                        trails[i][s] = trails[i][s - 1];
                    }
                    trails[i][0] = pos[i];
                }
            }
        }

        let mut boids = [BoidState {
            trail: [(0.0, 0.5); BOID_TRAIL_LEN],
            rgb: (0.4, 0.9, 1.0),
        }; BOID_COUNT];
        for (i, boid) in boids.iter_mut().enumerate() {
            let tint = (i as f32) / (BOID_COUNT as f32);
            let rgb = if i % 3 == 0 {
                lerp_rgb((0.36, 0.94, 0.98), (0.66, 0.98, 0.82), tint)
            } else if i % 3 == 1 {
                lerp_rgb((0.98, 0.72, 0.34), (0.98, 0.46, 0.52), tint)
            } else {
                lerp_rgb((0.52, 0.78, 1.0), (0.76, 0.58, 1.0), tint)
            };
            *boid = BoidState {
                trail: trails[i],
                rgb,
            };
        }

        Self {
            aspect,
            secs,
            boids,
        }
    }
}

/// Shades one Boids Flock pixel with dusk wind backdrop and luminous boid trails.
#[inline]
fn shade_boids_flock_pixel(sx: f32, v: f32, frame: &BoidsFlockFrame) -> (f32, f32, f32) {
    let span = frame.aspect.max(1.0);
    let wind = 0.5 + 0.5 * fast_sin(sx * 0.85 - frame.secs * 0.45 + v * 2.2);
    let mut rgb = lerp_rgb((0.022, 0.044, 0.095), (0.056, 0.105, 0.165), v * 0.75 + wind * 0.25);

    for boid in &frame.boids {
        for (t_idx, &(bx, by)) in boid.trail.iter().enumerate() {
            let mut dx = (sx - bx).abs();
            if dx > span * 0.5 {
                dx = span - dx;
            }
            let dy = v - by;
            let d2 = dx * dx + dy * dy;
            let radius = if t_idx == 0 { 0.115 } else { 0.088 - (t_idx as f32) * 0.012 };
            let r2 = radius * radius;
            if d2 < r2 {
                let falloff = smoothstep(r2, 0.0, d2);
                let weight = match t_idx {
                    0 => 0.92,
                    1 => 0.48,
                    2 => 0.26,
                    _ => 0.13,
                };
                let color = if t_idx == 0 {
                    lerp_rgb(boid.rgb, (1.0, 0.98, 0.92), falloff * 0.5)
                } else {
                    boid.rgb
                };
                rgb = add_rgb(rgb, color, falloff * weight);
            }
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Width of the falling sand cellular grid (`2 px` per grain at 160px strip width).
const SAND_W: usize = 80;
/// Height of the falling sand cellular grid matching the 18px strip height.
const SAND_H: usize = AMBIENT_FRAME_HEIGHT;

/// Stack-only precomputed frame state for `AmbientPreset::Sandpile`.
#[derive(Clone, Copy)]
struct SandpileFrame {
    /// Occupied grain palette index (`0 = empty`, `1..=255 = sand color`).
    cells: [u8; SAND_W * SAND_H],
    /// Horizontal pour nozzle columns in `0..SAND_W`.
    nozzles: [usize; 3],
    /// Wrapped frame time in seconds for sky shimmer.
    secs: f32,
}

impl SandpileFrame {
    /// Builds deterministic stack-only Falling Sand state with layered dunes and active avalanches.
    fn new(phase_ms: u64) -> Self {
        let wrapped = phase_ms % PHASE_WRAP_MS;
        let secs = (wrapped as f32) * 0.001;
        let tick = wrapped / 85;
        let epoch = tick / 28;
        let steps = (tick % 28) as usize + 8;

        let mut cells = [0u8; SAND_W * SAND_H];
        let epoch_f = epoch as f32;
        for x in 0..SAND_W {
            let u = (x as f32) / (SAND_W as f32);
            let dune = 4.0
                + 2.8 * fast_sin(u * TAU * 2.0 + epoch_f * 0.45)
                + 1.6 * fast_cos(u * TAU * 3.0 - epoch_f * 0.30);
            let h = (dune.round() as isize).clamp(2, (SAND_H as isize) - 6) as usize;
            for dy in 0..h {
                let y = SAND_H - 1 - dy;
                let strata = ((dy * 19 + x / 3 + (epoch as usize) * 11) % 240) as u8 + 1;
                cells[y * SAND_W + x] = strata;
            }
        }

        let mut nozzles = [16usize, 40usize, 64usize];
        for step in 0..steps {
            let t_step = (epoch * 28 + step as u64) as f32;
            for (n_idx, nozzle) in nozzles.iter_mut().enumerate() {
                let phase = t_step * (0.07 + 0.02 * (n_idx as f32)) + (n_idx as f32) * 2.1;
                let nx = ((0.5 + 0.42 * fast_sin(phase)) * ((SAND_W - 1) as f32)) as usize;
                *nozzle = nx.min(SAND_W - 1);
                let color = (((epoch * 29 + step as u64 * 5 + n_idx as u64 * 67) % 240) as u8) + 1;
                if cells[*nozzle] == 0 {
                    cells[*nozzle] = color;
                }
            }

            for y in (0..SAND_H - 1).rev() {
                for x in 0..SAND_W {
                    let idx = y * SAND_W + x;
                    let grain = cells[idx];
                    if grain == 0 {
                        continue;
                    }
                    let below = (y + 1) * SAND_W + x;
                    if cells[below] == 0 {
                        cells[below] = grain;
                        cells[idx] = 0;
                    } else {
                        let left_first = ((x + y + step) & 1) == 0;
                        let dl = (x + SAND_W - 1) % SAND_W;
                        let dr = (x + 1) % SAND_W;
                        let (first, second) = if left_first { (dl, dr) } else { (dr, dl) };
                        if cells[(y + 1) * SAND_W + first] == 0 {
                            cells[(y + 1) * SAND_W + first] = grain;
                            cells[idx] = 0;
                        } else if cells[(y + 1) * SAND_W + second] == 0 {
                            cells[(y + 1) * SAND_W + second] = grain;
                            cells[idx] = 0;
                        }
                    }
                }
            }

            if step % 6 == 5 {
                for x in 0..SAND_W {
                    if cells[3 * SAND_W + x] != 0 {
                        for y in (1..SAND_H).rev() {
                            cells[y * SAND_W + x] = cells[(y - 1) * SAND_W + x];
                        }
                        cells[x] = 0;
                    }
                }
            }
        }

        Self {
            cells,
            nozzles,
            secs,
        }
    }
}

/// Maps a falling-sand grain index (`1..=255`) to a warm desert/oasis palette color.
#[inline]
fn sand_palette_rgb(grain: u8) -> (f32, f32, f32) {
    let t = (f32::from(grain) / 255.0) * 4.0;
    if t < 1.0 {
        lerp_rgb((0.92, 0.72, 0.30), (0.94, 0.44, 0.20), t)
    } else if t < 2.0 {
        lerp_rgb((0.94, 0.44, 0.20), (0.86, 0.28, 0.44), t - 1.0)
    } else if t < 3.0 {
        lerp_rgb((0.86, 0.28, 0.44), (0.28, 0.76, 0.78), t - 2.0)
    } else {
        lerp_rgb((0.28, 0.76, 0.78), (0.96, 0.82, 0.42), (t - 3.0).clamp(0.0, 1.0))
    }
}

/// Shades one Falling Sand pixel with desert dusk backdrop, pour glow, and layered grains.
#[inline]
fn shade_sandpile_pixel(u: f32, v: f32, frame: &SandpileFrame) -> (f32, f32, f32) {
    let gx = ((u * (SAND_W as f32)) as usize).min(SAND_W - 1);
    let gy = ((v * (SAND_H as f32)) as usize).min(SAND_H - 1);

    let grain = frame.cells[gy * SAND_W + gx];
    if grain != 0 {
        let mut rgb = sand_palette_rgb(grain);
        let top_lit = gy == 0 || frame.cells[(gy - 1) * SAND_W + gx] == 0;
        if top_lit {
            rgb = add_rgb(rgb, (0.22, 0.18, 0.12), 0.7);
        } else {
            let depth = (gy as f32) / (SAND_H as f32);
            rgb = lerp_rgb(rgb, (0.14, 0.08, 0.06), depth * 0.28);
        }
        return (
            rgb.0.clamp(0.0, 1.0),
            rgb.1.clamp(0.0, 1.0),
            rgb.2.clamp(0.0, 1.0),
        );
    }

    let sky_shimmer = 0.5 + 0.5 * fast_sin(u * 5.0 + frame.secs * 0.35);
    let mut rgb = lerp_rgb((0.035, 0.032, 0.088), (0.14, 0.075, 0.125), v * 0.8 + sky_shimmer * 0.2);
    for &nozzle in &frame.nozzles {
        let dist = gx.abs_diff(nozzle);
        if dist <= 1 && gy <= 2 {
            let glow = if dist == 0 { 0.45 } else { 0.18 };
            rgb = add_rgb(rgb, (1.0, 0.82, 0.48), glow * (1.0 - (gy as f32) * 0.25));
        }
    }
    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Number of periodic raindrop wave sources in `AmbientPreset::WaveTank`.
const WAVE_DROP_COUNT: usize = 8;

/// Single periodic raindrop wave impulse in `WaveTankFrame`.
#[derive(Clone, Copy)]
struct WaveDrop {
    /// Horizontal drop coordinate in aspect-scaled space.
    sx: f32,
    /// Vertical drop coordinate in normalized `[0, 1]` space.
    v: f32,
    /// Elapsed seconds since this raindrop struck the tank surface.
    age: f32,
    /// Peak amplitude scaled by temporal damping.
    amp: f32,
}

/// Stack-only precomputed frame state for `AmbientPreset::WaveTank`.
#[derive(Clone, Copy)]
struct WaveTankFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Active raindrop impulses.
    drops: [WaveDrop; WAVE_DROP_COUNT],
}

impl WaveTankFrame {
    /// Builds deterministic stack-only Wave Tank raindrop impulses for `phase_ms` and `aspect`.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);
        let mut drops = [WaveDrop {
            sx: 0.0,
            v: 0.5,
            age: 0.0,
            amp: 0.0,
        }; WAVE_DROP_COUNT];

        for (i, drop) in drops.iter_mut().enumerate() {
            let idx = i as u64;
            let period = 2.4 + 0.35 * (i as f32);
            let offset = deterministic_unit_f32(811, idx) * period;
            let cycle = ((secs + offset) / period).floor() as u64;
            let age = wrap_positive(secs + offset, period);
            let sx = (0.06 + 0.88 * deterministic_unit_f32(821 + cycle, idx * 2 + 1)) * span;
            let v = 0.16 + 0.68 * deterministic_unit_f32(821 + cycle, idx * 2 + 2);
            let amp = (-age * 0.95).exp() * smoothstep(0.0, 0.08, age);
            *drop = WaveDrop { sx, v, age, amp };
        }

        Self {
            aspect,
            secs,
            drops,
        }
    }
}

/// Evaluates one damped 2D circular wave impulse at distance `r`.
#[inline]
fn eval_wave_impulse(r: f32, age: f32, amp: f32) -> f32 {
    let front = age * 1.45;
    if r > front + 0.25 {
        return 0.0;
    }
    let env = smoothstep(front + 0.25, front - 0.10, r) / (1.0 + r * 2.4);
    amp * env * fast_cos(r * 16.5 - age * 13.0)
}

/// Shades one Wave Tank pixel with damped raindrop interference and top/bottom wall reflections.
#[inline]
fn shade_wave_tank_pixel(sx: f32, v: f32, frame: &WaveTankFrame) -> (f32, f32, f32) {
    let mut height = 0.06 * fast_sin(sx * 1.8 + frame.secs * 0.9) * fast_cos(v * 3.1 - frame.secs * 0.6);
    let mut splash = 0.0f32;

    for drop in &frame.drops {
        let dx = sx - drop.sx;
        let dy = v - drop.v;
        let r = (dx * dx + dy * dy).sqrt();
        height += eval_wave_impulse(r, drop.age, drop.amp);

        let dy_top = v + drop.v;
        let r_top = (dx * dx + dy_top * dy_top).sqrt();
        height += 0.45 * eval_wave_impulse(r_top, drop.age, drop.amp);

        let dy_bot = v - (2.0 - drop.v);
        let r_bot = (dx * dx + dy_bot * dy_bot).sqrt();
        height += 0.45 * eval_wave_impulse(r_bot, drop.age, drop.amp);

        if drop.age < 0.28 && r < 0.18 {
            splash += (1.0 - drop.age / 0.28) * smoothstep(0.18, 0.0, r);
        }
    }

    let base = lerp_rgb((0.016, 0.052, 0.125), (0.028, 0.115, 0.205), v);
    let crest = height.clamp(0.0, 1.2);
    let trough = (-height).clamp(0.0, 1.0);
    let mut rgb = lerp_rgb(base, (0.04, 0.03, 0.16), trough * 0.55);
    rgb = add_rgb(rgb, (0.14, 0.78, 0.94), crest * 0.72);
    if crest > 0.35 {
        rgb = add_rgb(rgb, (0.76, 0.98, 1.0), (crest - 0.35) * 0.85);
    }
    if splash > 0.0 {
        rgb = add_rgb(rgb, (0.85, 0.98, 1.0), splash.min(1.0) * 0.65);
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Width of the compact toroidal Gray-Scott Reaction-Diffusion PDE grid.
const RD_W: usize = 40;
/// Height of the compact toroidal Gray-Scott Reaction-Diffusion PDE grid.
const RD_H: usize = 10;

/// Stack-only precomputed frame state for `AmbientPreset::ReactionDiffusion`.
#[derive(Clone, Copy)]
struct ReactionDiffusionFrame {
    /// Chemical `V` concentration field across the `RD_W x RD_H` toroidal grid.
    v_field: [f32; RD_W * RD_H],
    /// Smoothly cycling color phase in radians.
    color_phase: f32,
}

impl ReactionDiffusionFrame {
    /// Builds deterministic stack-only Gray-Scott Reaction-Diffusion state for `phase_ms`.
    fn new(phase_ms: u64) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let feed = 0.038 + 0.012 * fast_sin(secs * 0.24);
        let kill = 0.060 + 0.004 * fast_cos(secs * 0.19);

        let mut u_buf = [1.0f32; RD_W * RD_H];
        let mut v_buf = [0.0f32; RD_W * RD_H];
        let mut u_next = [1.0f32; RD_W * RD_H];
        let mut v_next = [0.0f32; RD_W * RD_H];

        for y in 0..RD_H {
            let fy = (y as f32) / (RD_H as f32);
            for x in 0..RD_W {
                let fx = (x as f32) / (RD_W as f32);
                let w1 = fast_sin(fx * TAU * 4.0 + secs * 0.55 + fast_cos(fy * TAU * 2.0 - secs * 0.35));
                let w2 = fast_cos(fx * TAU * 7.0 - secs * 0.42 + fy * TAU * 3.0);
                let w3 = fast_sin((fx * 5.0 - fy * 2.0) * TAU + secs * 0.31);
                let seed = ((w1 * 0.45 + w2 * 0.35 + w3 * 0.20) * 0.5 + 0.5).clamp(0.0, 1.0);
                let idx = y * RD_W + x;
                u_buf[idx] = 1.0 - 0.55 * seed;
                v_buf[idx] = 0.12 + 0.48 * seed * seed;
            }
        }

        for _ in 0..10usize {
            for y in 0..RD_H {
                let ym = if y == 0 { RD_H - 1 } else { y - 1 };
                let yp = if y + 1 == RD_H { 0 } else { y + 1 };
                for x in 0..RD_W {
                    let xm = if x == 0 { RD_W - 1 } else { x - 1 };
                    let xp = if x + 1 == RD_W { 0 } else { x + 1 };
                    let idx = y * RD_W + x;
                    let u_c = u_buf[idx];
                    let v_c = v_buf[idx];
                    let lap_u = 0.20
                        * (u_buf[y * RD_W + xm]
                            + u_buf[y * RD_W + xp]
                            + u_buf[ym * RD_W + x]
                            + u_buf[yp * RD_W + x])
                        + 0.05
                            * (u_buf[ym * RD_W + xm]
                                + u_buf[ym * RD_W + xp]
                                + u_buf[yp * RD_W + xm]
                                + u_buf[yp * RD_W + xp])
                        - u_c;
                    let lap_v = 0.20
                        * (v_buf[y * RD_W + xm]
                            + v_buf[y * RD_W + xp]
                            + v_buf[ym * RD_W + x]
                            + v_buf[yp * RD_W + x])
                        + 0.05
                            * (v_buf[ym * RD_W + xm]
                                + v_buf[ym * RD_W + xp]
                                + v_buf[yp * RD_W + xm]
                                + v_buf[yp * RD_W + xp])
                        - v_c;
                    let uvv = u_c * v_c * v_c;
                    u_next[idx] = (u_c + 0.18 * lap_u - uvv + feed * (1.0 - u_c)).clamp(0.0, 1.0);
                    v_next[idx] =
                        (v_c + 0.09 * lap_v + uvv - (feed + kill) * v_c).clamp(0.0, 1.0);
                }
            }
            u_buf = u_next;
            v_buf = v_next;
        }

        Self {
            v_field: v_buf,
            color_phase: secs * 0.22,
        }
    }
}

/// Shades one Reaction-Diffusion pixel via toroidal bilinear sampling of the Gray-Scott `V` field.
#[inline]
fn shade_reaction_diffusion_pixel(u: f32, v: f32, frame: &ReactionDiffusionFrame) -> (f32, f32, f32) {
    let gx = u * (RD_W as f32);
    let gy = v * (RD_H as f32);
    let x0 = (gx.floor() as usize) % RD_W;
    let y0 = (gy.floor() as usize) % RD_H;
    let x1 = (x0 + 1) % RD_W;
    let y1 = (y0 + 1) % RD_H;
    let fx = gx - gx.floor();
    let fy = gy - gy.floor();

    let v00 = frame.v_field[y0 * RD_W + x0];
    let v10 = frame.v_field[y0 * RD_W + x1];
    let v01 = frame.v_field[y1 * RD_W + x0];
    let v11 = frame.v_field[y1 * RD_W + x1];
    let top = v00 + (v10 - v00) * fx;
    let bot = v01 + (v11 - v01) * fx;
    let val = ((top + (bot - top) * fy - 0.08) * 2.1).clamp(0.0, 1.0);

    let shift = 0.5 + 0.5 * fast_sin(frame.color_phase);
    let mid_rgb = lerp_rgb((0.10, 0.68, 0.72), (0.52, 0.28, 0.84), shift);
    let peak_rgb = lerp_rgb((0.96, 0.76, 0.36), (0.38, 0.98, 0.74), shift);
    let rgb = if val < 0.52 {
        lerp_rgb((0.025, 0.030, 0.085), mid_rgb, val / 0.52)
    } else {
        lerp_rgb(mid_rgb, peak_rgb, (val - 0.52) / 0.48)
    };

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Width of the Ant Colony pheromone terrain grid.
const ANT_W: usize = 80;
/// Height of the Ant Colony pheromone terrain grid.
const ANT_H: usize = AMBIENT_FRAME_HEIGHT;
/// Number of foraging ants simulated in `AmbientPreset::AntColony`.
const ANT_COUNT: usize = 16;

/// Stack-only precomputed frame state for `AmbientPreset::AntColony`.
#[derive(Clone, Copy)]
struct AntColonyFrame {
    /// Pheromone intensity across `ANT_W x ANT_H` (`0..=255`).
    pheromone: [u8; ANT_W * ANT_H],
    /// Current foraging ant `(x, y)` grid coordinates.
    ants: [(u8, u8); ANT_COUNT],
}

impl AntColonyFrame {
    /// Builds deterministic stack-only Ant Colony pheromone trails and foraging ants for `phase_ms`.
    fn new(phase_ms: u64) -> Self {
        let wrapped = phase_ms % PHASE_WRAP_MS;
        let tick = wrapped / 120;
        let epoch = tick / 32;
        let steps = (tick % 32) as usize + 8;

        let mut pheromone = [0u8; ANT_W * ANT_H];
        let epoch_f = epoch as f32;
        for x in 0..ANT_W {
            let u = (x as f32) / (ANT_W as f32);
            let path_a = ((0.5 + 0.32 * fast_sin(u * TAU * 2.0 + epoch_f * 0.7)) * ((ANT_H - 1) as f32))
                as usize;
            let path_b = ((0.5 + 0.30 * fast_cos(u * TAU * 3.0 - epoch_f * 0.5)) * ((ANT_H - 1) as f32))
                as usize;
            pheromone[path_a.min(ANT_H - 1) * ANT_W + x] = 90;
            pheromone[path_b.min(ANT_H - 1) * ANT_W + x] =
                pheromone[path_b.min(ANT_H - 1) * ANT_W + x].saturating_add(70);
        }

        const DIRS: [(isize, isize); 8] = [
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
            (0, -1),
            (1, -1),
        ];

        let mut ant_pos = [(0usize, 0usize, 0usize); ANT_COUNT];
        for (i, slot) in ant_pos.iter_mut().enumerate() {
            let idx = i as u64;
            let ax = (deterministic_unit_f32(941 + epoch, idx * 3 + 1) * (ANT_W as f32)) as usize;
            let ay = (deterministic_unit_f32(941 + epoch, idx * 3 + 2) * (ANT_H as f32)) as usize;
            let dir = (deterministic_unit_f32(941 + epoch, idx * 3 + 3) * 8.0) as usize;
            *slot = (ax % ANT_W, ay % ANT_H, dir % 8);
        }

        for step in 0..steps {
            for (i, (ax, ay, dir)) in ant_pos.iter_mut().enumerate() {
                let d_left = (*dir + 7) % 8;
                let d_fwd = *dir;
                let d_right = (*dir + 1) % 8;

                let sample = |d: usize| -> u8 {
                    let (dx, dy) = DIRS[d];
                    let nx = ((*ax as isize + dx).rem_euclid(ANT_W as isize)) as usize;
                    let ny = ((*ay as isize + dy).rem_euclid(ANT_H as isize)) as usize;
                    pheromone[ny * ANT_W + nx]
                };

                let here = pheromone[*ay * ANT_W + *ax];
                let pl = sample(d_left);
                let pf = sample(d_fwd);
                let pr = sample(d_right);

                if here > 180 {
                    *dir = if ((i + step) & 1) == 0 { d_right } else { d_left };
                } else if pl > pf && pl >= pr {
                    *dir = d_left;
                } else if pr > pf && pr > pl {
                    *dir = d_right;
                } else if (step + i) % 5 == 0 {
                    *dir = if ((step ^ i) & 1) == 0 { d_left } else { d_right };
                }

                let (dx, dy) = DIRS[*dir];
                *ax = ((*ax as isize + dx).rem_euclid(ANT_W as isize)) as usize;
                *ay = ((*ay as isize + dy).rem_euclid(ANT_H as isize)) as usize;
                let cell = &mut pheromone[*ay * ANT_W + *ax];
                *cell = cell.saturating_add(56);
            }

            if step % 4 == 3 {
                for p in &mut pheromone {
                    *p = p.saturating_sub(3);
                }
            }
        }

        let mut ants = [(0u8, 0u8); ANT_COUNT];
        for (dst, &(ax, ay, _)) in ants.iter_mut().zip(ant_pos.iter()) {
            *dst = (ax as u8, ay as u8);
        }

        Self { pheromone, ants }
    }
}

/// Shades one Ant Colony pixel with dark terrain, glowing pheromone trails, and foraging ants.
#[inline]
fn shade_ant_colony_pixel(u: f32, v: f32, frame: &AntColonyFrame) -> (f32, f32, f32) {
    let gx = ((u * (ANT_W as f32)) as usize).min(ANT_W - 1);
    let gy = ((v * (ANT_H as f32)) as usize).min(ANT_H - 1);

    let grain = 0.012 * (((gx * 13 + gy * 7) & 3) as f32);
    let mut rgb = (0.024 + grain, 0.022 + grain, 0.032 + grain);

    let p = f32::from(frame.pheromone[gy * ANT_W + gx]) / 255.0;
    if p > 0.01 {
        let trail_rgb = if p < 0.55 {
            lerp_rgb((0.06, 0.34, 0.24), (0.36, 0.86, 0.34), p / 0.55)
        } else {
            lerp_rgb((0.36, 0.86, 0.34), (0.98, 0.82, 0.28), (p - 0.55) / 0.45)
        };
        rgb = lerp_rgb(rgb, trail_rgb, (p * 1.15).min(0.95));
    }

    for &(ax, ay) in &frame.ants {
        let dx = gx.abs_diff(usize::from(ax));
        let dy = gy.abs_diff(usize::from(ay));
        if dx == 0 && dy == 0 {
            rgb = (1.0, 0.94, 0.72);
            break;
        } else if dx + dy == 1 {
            rgb = add_rgb(rgb, (0.96, 0.48, 0.16), 0.16);
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
}

/// Number of gravitating bodies simulated in `AmbientPreset::GravityOrbits`.
const ORBIT_BODY_COUNT: usize = 6;
/// Number of trail samples per orbiting body (index `0` is the current body position).
const ORBIT_TRAIL_LEN: usize = 6;

/// Single celestial body with orbital trail and color tint.
#[derive(Clone, Copy)]
struct OrbitBody {
    /// Recent positions `(sx, v)` from head `[0]` to oldest tail `[ORBIT_TRAIL_LEN - 1]`.
    trail: [(f32, f32); ORBIT_TRAIL_LEN],
    /// Visual core radius in aspect-scaled coordinates.
    radius: f32,
    /// Luminous RGB color of this body and its trail.
    rgb: (f32, f32, f32),
}

/// Stack-only precomputed frame state for `AmbientPreset::GravityOrbits`.
#[derive(Clone, Copy)]
struct GravityOrbitsFrame {
    /// Frame aspect ratio (`width / height`).
    aspect: f32,
    /// Wrapped frame time in seconds.
    secs: f32,
    /// Simulated celestial bodies and their luminous trails.
    bodies: [OrbitBody; ORBIT_BODY_COUNT],
}

impl GravityOrbitsFrame {
    /// Builds deterministic stack-only N-body Gravity Orbits state via softened symplectic Euler integration.
    fn new(phase_ms: u64, aspect: f32) -> Self {
        let secs = ((phase_ms % PHASE_WRAP_MS) as f32) * 0.001;
        let span = aspect.max(1.0);
        let cx = span * 0.50;
        let t0 = secs - 1.2;

        let masses = [2.2f32, 1.8f32, 0.25f32, 0.22f32, 0.20f32, 0.18f32];
        let mut pos = [(cx, 0.5f32); ORBIT_BODY_COUNT];
        let mut vel = [(0.0f32, 0.0f32); ORBIT_BODY_COUNT];
        let mut trails = [[(cx, 0.5f32); ORBIT_TRAIL_LEN]; ORBIT_BODY_COUNT];

        let star_sep = span * 0.18;
        let star_ang = t0 * 0.18;
        pos[0] = (cx - star_sep * fast_cos(star_ang), 0.50 + 0.10 * fast_sin(star_ang));
        vel[0] = (star_sep * 0.18 * fast_sin(star_ang), 0.10 * 0.18 * fast_cos(star_ang));
        pos[1] = (cx + star_sep * fast_cos(star_ang), 0.50 - 0.10 * fast_sin(star_ang));
        vel[1] = (-star_sep * 0.18 * fast_sin(star_ang), -0.10 * 0.18 * fast_cos(star_ang));

        for i in 2..ORBIT_BODY_COUNT {
            let k = (i - 2) as f32;
            let omega = 0.26 + 0.07 * k;
            let ang = t0 * omega + k * 1.57;
            let rx = span * (0.26 + 0.05 * k);
            let ry = 0.26 + 0.04 * (k % 2.0);
            pos[i] = (cx + rx * fast_cos(ang), 0.50 + ry * fast_sin(ang));
            vel[i] = (
                -rx * omega * fast_sin(ang) * 0.72,
                ry * omega * fast_cos(ang) * 0.72,
            );
        }

        for i in 0..ORBIT_BODY_COUNT {
            for slot in &mut trails[i] {
                *slot = pos[i];
            }
        }

        let dt = 0.055f32;
        let soft_sq = 0.065f32;
        let g_const = 0.14f32;
        for step in 0..16usize {
            let mut acc = [(0.0f32, 0.0f32); ORBIT_BODY_COUNT];
            for i in 0..ORBIT_BODY_COUNT {
                for j in 0..ORBIT_BODY_COUNT {
                    if i == j {
                        continue;
                    }
                    let dx = pos[j].0 - pos[i].0;
                    let dy = pos[j].1 - pos[i].1;
                    let dist_sq = dx * dx + dy * dy + soft_sq;
                    let inv_dist = 1.0 / dist_sq.sqrt();
                    let force = g_const * masses[j] * inv_dist * inv_dist * inv_dist;
                    acc[i].0 += dx * force;
                    acc[i].1 += dy * force;
                }
                acc[i].0 += (cx - pos[i].0) * 0.06;
                acc[i].1 += (0.50 - pos[i].1) * 0.28;
            }
            for i in 0..ORBIT_BODY_COUNT {
                vel[i].0 = (vel[i].0 + acc[i].0 * dt).clamp(-1.4, 1.4);
                vel[i].1 = (vel[i].1 + acc[i].1 * dt).clamp(-0.9, 0.9);
                pos[i].0 = (pos[i].0 + vel[i].0 * dt).clamp(0.08, span - 0.08);
                pos[i].1 = (pos[i].1 + vel[i].1 * dt).clamp(0.08, 0.92);
                if step >= 10 {
                    for s in (1..ORBIT_TRAIL_LEN).rev() {
                        trails[i][s] = trails[i][s - 1];
                    }
                    trails[i][0] = pos[i];
                }
            }
        }

        let palette = [
            (1.0, 0.84, 0.42),
            (0.58, 0.86, 1.0),
            (0.32, 0.96, 0.86),
            (0.98, 0.46, 0.56),
            (0.74, 0.56, 1.0),
            (0.62, 0.98, 0.46),
        ];
        let radii = [0.135f32, 0.120, 0.082, 0.078, 0.074, 0.072];

        let mut bodies = [OrbitBody {
            trail: [(cx, 0.5); ORBIT_TRAIL_LEN],
            radius: 0.08,
            rgb: (1.0, 1.0, 1.0),
        }; ORBIT_BODY_COUNT];
        for i in 0..ORBIT_BODY_COUNT {
            bodies[i] = OrbitBody {
                trail: trails[i],
                radius: radii[i],
                rgb: palette[i],
            };
        }

        Self {
            aspect,
            secs,
            bodies,
        }
    }
}

/// Shades one Gravity Orbits pixel with deep-space backdrop, binary cores, and orbital trails.
#[inline]
fn shade_gravity_orbits_pixel(sx: f32, v: f32, frame: &GravityOrbitsFrame) -> (f32, f32, f32) {
    let neb = 0.5 + 0.5 * fast_sin(sx * 0.72 + frame.secs * 0.18 + fast_cos(v * 2.4));
    let mut rgb = lerp_rgb((0.012, 0.016, 0.048), (0.038, 0.032, 0.095), neb * 0.7 + v * 0.3);

    for (b_idx, body) in frame.bodies.iter().enumerate() {
        for (t_idx, &(bx, by)) in body.trail.iter().enumerate() {
            let dx = sx - bx;
            let dy = v - by;
            let d2 = dx * dx + dy * dy;
            let rad = if t_idx == 0 {
                body.radius * 1.85
            } else {
                body.radius * (1.15 - (t_idx as f32) * 0.13).max(0.35)
            };
            let r2 = rad * rad;
            if d2 < r2 {
                let g = smoothstep(r2, 0.0, d2);
                let weight = if t_idx == 0 {
                    if b_idx < 2 { 1.10 } else { 0.92 }
                } else {
                    0.46 * (1.0 - (t_idx as f32) / (ORBIT_TRAIL_LEN as f32))
                };
                let color = if t_idx == 0 {
                    lerp_rgb(body.rgb, (1.0, 0.99, 0.96), g * 0.65)
                } else {
                    body.rgb
                };
                rgb = add_rgb(rgb, color, g * weight);
            }
        }
    }

    (
        rgb.0.clamp(0.0, 1.0),
        rgb.1.clamp(0.0, 1.0),
        rgb.2.clamp(0.0, 1.0),
    )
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

/// Stack-allocated frame state and column tables for Assembly Line.
struct AssemblyLineTables {
    /// Precomputed Assembly Line stations, workpieces, crane, and sparks for this frame.
    frame: AssemblyLineFrame,
    /// Aspect-scaled horizontal pixel centers `u * aspect`.
    sx: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated per-column DDA raycast tables for Corridor Crawl (`0` heap allocations).
struct CorridorCrawlTables {
    /// Precomputed patrol camera pose and depth-sorted billboards for this frame.
    frame: CorridorCrawlFrame,
    /// Normalized horizontal pixel centers `u` across `0..width`.
    u: [f32; MAX_AMBIENT_WIDTH],
    /// Single DDA raycast result and z-buffer entry per horizontal column.
    columns: [CorridorColumnHit; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated column coordinate tables for Torchlit Dungeon (`0` heap allocations).
struct TorchlitDungeonTables {
    /// Precomputed wall torches, corridor sconces, and rising embers for this frame.
    frame: TorchlitDungeonFrame,
    /// Normalized horizontal pixel centers `u` across `0..width`.
    u: [f32; MAX_AMBIENT_WIDTH],
    /// Aspect-scaled horizontal pixel centers `u * frame.aspect` across `0..width`.
    sx: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated column coordinate tables for Rain on Glass (`0` heap allocations).
struct RainOnGlassTables {
    /// Precomputed twilight bokeh orbs, glass streaks, and ripples for this frame.
    frame: RainOnGlassFrame,
    /// Normalized horizontal pixel centers `u` across `0..width`.
    u: [f32; MAX_AMBIENT_WIDTH],
    /// Aspect-scaled horizontal pixel centers `u * frame.aspect` across `0..width`.
    sx: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated column coordinate tables for Koi Pond (`0` heap allocations).
struct KoiPondTables {
    /// Precomputed pond ripples, koi fish, and lily pads for this frame.
    frame: KoiPondFrame,
    /// Normalized horizontal pixel centers `u` across `0..width`.
    u: [f32; MAX_AMBIENT_WIDTH],
    /// Aspect-scaled horizontal pixel centers `u * frame.aspect` across `0..width`.
    sx: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated column coordinate tables for Solar Eclipse (`0` heap allocations).
struct SolarEclipseTables {
    /// Precomputed eclipse disc, corona flare, stars, and dust motes for this frame.
    frame: SolarEclipseFrame,
    /// Aspect-scaled horizontal pixel centers `u * frame.aspect` across `0..width`.
    sx: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated column coordinate tables for Neon Skyline (`0` heap allocations).
struct NeonSkylineTables {
    /// Precomputed skyline parallax offsets, traffic streaks, and rain for this frame.
    frame: NeonSkylineFrame,
    /// Aspect-scaled horizontal pixel centers `u * frame.aspect` across `0..width`.
    sx: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated column coordinate tables for Campfire Night (`0` heap allocations).
struct CampfireNightTables {
    /// Precomputed campfire flicker, stars, rising embers, and fireflies for this frame.
    frame: CampfireNightFrame,
    /// Aspect-scaled horizontal pixel centers `u * frame.aspect` across `0..width`.
    sx: [f32; MAX_AMBIENT_WIDTH],
}

/// Stack-allocated generic column coordinate table (`u` or `sx`) for simulation presets (`0` heap allocations).
struct CoordFrameTables<F> {
    /// Precomputed frame state for the preset.
    frame: F,
    /// Hoisted per-column coordinate (`u` or `u * aspect`) across `0..width`.
    coord: [f32; MAX_AMBIENT_WIDTH],
}

impl<F> CoordFrameTables<F> {
    /// Builds a table hoisting normalized horizontal centers `u` across `0..width`.
    fn with_u(frame: F, width: usize) -> Self {
        let width_f32 = width as f32;
        let mut coord = [0.0; MAX_AMBIENT_WIDTH];
        for (x, slot) in coord.iter_mut().take(width).enumerate() {
            *slot = (x as f32 + 0.5) / width_f32;
        }
        Self { frame, coord }
    }

    /// Builds a table hoisting aspect-scaled horizontal centers `u * aspect` across `0..width`.
    fn with_sx(frame: F, width: usize, aspect: f32) -> Self {
        let width_f32 = width as f32;
        let mut coord = [0.0; MAX_AMBIENT_WIDTH];
        for (x, slot) in coord.iter_mut().take(width).enumerate() {
            *slot = ((x as f32 + 0.5) / width_f32) * aspect;
        }
        Self { frame, coord }
    }
}

/// Stack-only hoisted frame and column tables covering all 21 built-in presets with zero heap allocations.
///
/// Kept unboxed intentionally so every ambient frame executes with strictly zero heap allocations.
#[allow(clippy::large_enum_variant)]
enum PreparedFrameTables {
    /// Hoisted tables for `AmbientPreset::AuroraDrift`.
    Aurora(AuroraTables),
    /// Hoisted tables for `AmbientPreset::LiquidPlasma`.
    Plasma(PlasmaTables),
    /// Hoisted tables for `AmbientPreset::BreathingMoire`.
    Moire(MoireTables),
    /// Hoisted tables for `AmbientPreset::LavaFlow`.
    Lava(LavaTables),
    /// Hoisted tables for `AmbientPreset::Aquarium`.
    Aquarium(AquariumTables),
    /// Hoisted tables for `AmbientPreset::Space`.
    Space(SpaceTables),
    /// Hoisted tables for `AmbientPreset::AssemblyLine`.
    AssemblyLine(AssemblyLineTables),
    /// Hoisted per-column DDA tables for `AmbientPreset::CorridorCrawl`.
    CorridorCrawl(CorridorCrawlTables),
    /// Hoisted coordinate and torch tables for `AmbientPreset::TorchlitDungeon`.
    TorchlitDungeon(TorchlitDungeonTables),
    /// Hoisted coordinate and bokeh tables for `AmbientPreset::RainOnGlass`.
    RainOnGlass(RainOnGlassTables),
    /// Hoisted coordinate and pond tables for `AmbientPreset::KoiPond`.
    KoiPond(KoiPondTables),
    /// Hoisted coordinate and corona tables for `AmbientPreset::SolarEclipse`.
    SolarEclipse(SolarEclipseTables),
    /// Hoisted coordinate and skyline tables for `AmbientPreset::NeonSkyline`.
    NeonSkyline(NeonSkylineTables),
    /// Hoisted coordinate and campfire tables for `AmbientPreset::CampfireNight`.
    CampfireNight(CampfireNightTables),
    /// Hoisted coordinate and bit-grid tables for `AmbientPreset::GameOfLife`.
    GameOfLife(CoordFrameTables<GameOfLifeFrame>),
    /// Hoisted coordinate and boid tables for `AmbientPreset::BoidsFlock`.
    BoidsFlock(CoordFrameTables<BoidsFlockFrame>),
    /// Hoisted coordinate and sand grid tables for `AmbientPreset::Sandpile`.
    Sandpile(CoordFrameTables<SandpileFrame>),
    /// Hoisted coordinate and wave impulse tables for `AmbientPreset::WaveTank`.
    WaveTank(CoordFrameTables<WaveTankFrame>),
    /// Hoisted coordinate and Turing field tables for `AmbientPreset::ReactionDiffusion`.
    ReactionDiffusion(CoordFrameTables<ReactionDiffusionFrame>),
    /// Hoisted coordinate and pheromone grid tables for `AmbientPreset::AntColony`.
    AntColony(CoordFrameTables<AntColonyFrame>),
    /// Hoisted coordinate and orbital body tables for `AmbientPreset::GravityOrbits`.
    GravityOrbits(CoordFrameTables<GravityOrbitsFrame>),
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
            AmbientPreset::AuroraDrift => {
                let mut tables = AuroraTables {
                    w1: [0.0; MAX_AMBIENT_WIDTH],
                    w2: [0.0; MAX_AMBIENT_WIDTH],
                    w3: [0.0; MAX_AMBIENT_WIDTH],
                    shimmer: [0.0; MAX_AMBIENT_WIDTH],
                };
                populate_aurora_tables(&mut tables, width, t, use_neon);
                Self::Aurora(tables)
            }
            AmbientPreset::LiquidPlasma => {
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
            AmbientPreset::BreathingMoire => {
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
            AmbientPreset::LavaFlow => {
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
            AmbientPreset::Aquarium => {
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
            AmbientPreset::Space => {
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
            AmbientPreset::AssemblyLine => {
                let frame = AssemblyLineFrame::new(phase_ms, aspect);
                let mut tables = AssemblyLineTables {
                    frame,
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    tables.sx[x] = ((x as f32 + 0.5) / width_f32) * frame.aspect;
                }
                Self::AssemblyLine(tables)
            }
            AmbientPreset::CorridorCrawl => {
                let frame = CorridorCrawlFrame::new(phase_ms, aspect);
                let mut tables = CorridorCrawlTables {
                    frame,
                    u: [0.0; MAX_AMBIENT_WIDTH],
                    columns: [CorridorColumnHit::empty(); MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    let u = (x as f32 + 0.5) / width_f32;
                    tables.u[x] = u;
                    tables.columns[x] = cast_corridor_column(u, &tables.frame);
                }
                Self::CorridorCrawl(tables)
            }
            AmbientPreset::TorchlitDungeon => {
                let frame = TorchlitDungeonFrame::new(phase_ms, aspect);
                let mut tables = TorchlitDungeonTables {
                    frame,
                    u: [0.0; MAX_AMBIENT_WIDTH],
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    let u = (x as f32 + 0.5) / width_f32;
                    tables.u[x] = u;
                    tables.sx[x] = u * tables.frame.aspect;
                }
                Self::TorchlitDungeon(tables)
            }
            AmbientPreset::RainOnGlass => {
                let frame = RainOnGlassFrame::new(phase_ms, aspect);
                let mut tables = RainOnGlassTables {
                    frame,
                    u: [0.0; MAX_AMBIENT_WIDTH],
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    let u = (x as f32 + 0.5) / width_f32;
                    tables.u[x] = u;
                    tables.sx[x] = u * tables.frame.aspect;
                }
                Self::RainOnGlass(tables)
            }
            AmbientPreset::KoiPond => {
                let frame = KoiPondFrame::new(phase_ms, aspect);
                let mut tables = KoiPondTables {
                    frame,
                    u: [0.0; MAX_AMBIENT_WIDTH],
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    let u = (x as f32 + 0.5) / width_f32;
                    tables.u[x] = u;
                    tables.sx[x] = u * tables.frame.aspect;
                }
                Self::KoiPond(tables)
            }
            AmbientPreset::SolarEclipse => {
                let frame = SolarEclipseFrame::new(phase_ms, aspect);
                let mut tables = SolarEclipseTables {
                    frame,
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    tables.sx[x] = ((x as f32 + 0.5) / width_f32) * tables.frame.aspect;
                }
                Self::SolarEclipse(tables)
            }
            AmbientPreset::NeonSkyline => {
                let frame = NeonSkylineFrame::new(phase_ms, aspect);
                let mut tables = NeonSkylineTables {
                    frame,
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    tables.sx[x] = ((x as f32 + 0.5) / width_f32) * tables.frame.aspect;
                }
                Self::NeonSkyline(tables)
            }
            AmbientPreset::CampfireNight => {
                let frame = CampfireNightFrame::new(phase_ms, aspect);
                let mut tables = CampfireNightTables {
                    frame,
                    sx: [0.0; MAX_AMBIENT_WIDTH],
                };
                for x in 0..width {
                    tables.sx[x] = ((x as f32 + 0.5) / width_f32) * tables.frame.aspect;
                }
                Self::CampfireNight(tables)
            }
            AmbientPreset::GameOfLife => {
                Self::GameOfLife(CoordFrameTables::with_u(GameOfLifeFrame::new(phase_ms), width))
            }
            AmbientPreset::BoidsFlock => {
                let frame = BoidsFlockFrame::new(phase_ms, aspect);
                Self::BoidsFlock(CoordFrameTables::with_sx(frame, width, frame.aspect))
            }
            AmbientPreset::Sandpile => {
                Self::Sandpile(CoordFrameTables::with_u(SandpileFrame::new(phase_ms), width))
            }
            AmbientPreset::WaveTank => {
                let frame = WaveTankFrame::new(phase_ms, aspect);
                Self::WaveTank(CoordFrameTables::with_sx(frame, width, frame.aspect))
            }
            AmbientPreset::ReactionDiffusion => Self::ReactionDiffusion(CoordFrameTables::with_u(
                ReactionDiffusionFrame::new(phase_ms),
                width,
            )),
            AmbientPreset::AntColony => {
                Self::AntColony(CoordFrameTables::with_u(AntColonyFrame::new(phase_ms), width))
            }
            AmbientPreset::GravityOrbits => {
                let frame = GravityOrbitsFrame::new(phase_ms, aspect);
                Self::GravityOrbits(CoordFrameTables::with_sx(frame, width, frame.aspect))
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
            Self::AssemblyLine(tables) => synthesize_assembly_line_row(tables, v, width, row),
            Self::CorridorCrawl(tables) => synthesize_corridor_crawl_row(tables, v, width, row),
            Self::TorchlitDungeon(tables) => synthesize_torchlit_dungeon_row(tables, v, width, row),
            Self::RainOnGlass(tables) => synthesize_rain_on_glass_row(tables, v, width, row),
            Self::KoiPond(tables) => synthesize_koi_pond_row(tables, v, width, row),
            Self::SolarEclipse(tables) => synthesize_solar_eclipse_row(tables, v, width, row),
            Self::NeonSkyline(tables) => synthesize_neon_skyline_row(tables, v, width, row),
            Self::CampfireNight(tables) => synthesize_campfire_night_row(tables, v, width, row),
            Self::GameOfLife(tables) => {
                synthesize_coord_row(tables, width, row, |u, f| shade_game_of_life_pixel(u, v, f))
            }
            Self::BoidsFlock(tables) => {
                synthesize_coord_row(tables, width, row, |sx, f| shade_boids_flock_pixel(sx, v, f))
            }
            Self::Sandpile(tables) => {
                synthesize_coord_row(tables, width, row, |u, f| shade_sandpile_pixel(u, v, f))
            }
            Self::WaveTank(tables) => {
                synthesize_coord_row(tables, width, row, |sx, f| shade_wave_tank_pixel(sx, v, f))
            }
            Self::ReactionDiffusion(tables) => synthesize_coord_row(tables, width, row, |u, f| {
                shade_reaction_diffusion_pixel(u, v, f)
            }),
            Self::AntColony(tables) => {
                synthesize_coord_row(tables, width, row, |u, f| shade_ant_colony_pixel(u, v, f))
            }
            Self::GravityOrbits(tables) => synthesize_coord_row(tables, width, row, |sx, f| {
                shade_gravity_orbits_pixel(sx, v, f)
            }),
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

/// Synthesizes one row of Assembly Line pixels: backdrop wall/belt/rollers followed by row- and span-culled factory entities.
fn synthesize_assembly_line_row(
    tables: &AssemblyLineTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = render_assembly_line_backdrop(tables.sx[x], v, frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }

    if v <= 0.30 {
        let cols = sx_span_to_cols(
            frame.trolley_x - 0.30,
            frame.trolley_x + 0.30,
            width,
            frame.aspect,
        );
        for x in cols {
            let rgb =
                blend_assembly_trolley((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, frame);
            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    if (0.44..=ASSEMBLY_BELT_TOP_V + 0.05).contains(&v) {
        for piece in &frame.workpieces {
            if v < piece.top_v - 0.04 || v > ASSEMBLY_BELT_TOP_V + 0.04 {
                continue;
            }
            let cols = sx_span_to_cols(
                piece.cx - ASSEMBLY_WORKPIECE_HALF_W - 0.06,
                piece.cx + ASSEMBLY_WORKPIECE_HALF_W + 0.06,
                width,
                frame.aspect,
            );
            for x in cols {
                let rgb = blend_assembly_workpiece(
                    (row.r[x], row.g[x], row.b[x]),
                    tables.sx[x],
                    v,
                    piece,
                );
                row.r[x] = rgb.0;
                row.g[x] = rgb.1;
                row.b[x] = rgb.2;
            }
        }
    }

    if v <= 0.62 {
        let cols = sx_span_to_cols(
            frame.press_x - 0.36,
            frame.press_x + 0.36,
            width,
            frame.aspect,
        );
        for x in cols {
            let rgb = blend_assembly_press((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, frame);
            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    if v <= 0.68 {
        let cols = sx_span_to_cols(
            frame.weld_x - 0.44,
            frame.weld_x + 0.44,
            width,
            frame.aspect,
        );
        for x in cols {
            let rgb =
                blend_assembly_welder_arm((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, frame);
            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    if v <= 0.78 {
        let cols = sx_span_to_cols(
            frame.scan_x - 0.46,
            frame.scan_x + 0.46,
            width,
            frame.aspect,
        );
        for x in cols {
            let rgb =
                blend_assembly_scanner((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, frame);
            row.r[x] = rgb.0;
            row.g[x] = rgb.1;
            row.b[x] = rgb.2;
        }
    }

    if frame.arc_intensity > 0.01 {
        let ady = v - frame.weld_tip.1;
        if ady * ady < 0.36 {
            let cols = sx_span_to_cols(
                frame.weld_tip.0 - 0.62,
                frame.weld_tip.0 + 0.62,
                width,
                frame.aspect,
            );
            for x in cols {
                let rgb =
                    blend_assembly_weld_arc((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, frame);
                row.r[x] = rgb.0;
                row.g[x] = rgb.1;
                row.b[x] = rgb.2;
            }
        }

        for spark in &frame.sparks {
            if spark.alpha <= 0.01 {
                continue;
            }
            let margin = spark.radius * 2.2;
            let min_y = spark.y.min(spark.tail_y) - margin;
            let max_y = spark.y.max(spark.tail_y) + margin;
            if v < min_y || v > max_y {
                continue;
            }
            let min_x = spark.x.min(spark.tail_x) - margin;
            let max_x = spark.x.max(spark.tail_x) + margin;
            let cols = sx_span_to_cols(min_x, max_x, width, frame.aspect);
            for x in cols {
                let rgb =
                    blend_assembly_spark((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, spark);
                row.r[x] = rgb.0;
                row.g[x] = rgb.1;
                row.b[x] = rgb.2;
            }
        }
    }

    if v < 0.17 {
        for beacon in &frame.beacons {
            let cols = sx_span_to_cols(beacon.cx - 0.12, beacon.cx + 0.12, width, frame.aspect);
            for x in cols {
                let rgb =
                    blend_assembly_beacon((row.r[x], row.g[x], row.b[x]), tables.sx[x], v, beacon);
                row.r[x] = rgb.0;
                row.g[x] = rgb.1;
                row.b[x] = rgb.2;
            }
        }
    }
}

/// Synthesizes one Corridor Crawl scanline in O(width) using hoisted per-column DDA hits and row-constant floor/ceiling depth.
fn synthesize_corridor_crawl_row(
    tables: &CorridorCrawlTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
) {
    let frame = &tables.frame;
    let dy = (v - frame.horizon_v).abs().max(0.015);
    let row_dist = (CORRIDOR_WALL_HEIGHT_SCALE / dy).min(14.0);
    let row_fog = corridor_fog(row_dist);
    for x in 0..width {
        let rgb =
            shade_corridor_pixel(tables.u[x], v, row_dist, row_fog, &tables.columns[x], frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one Torchlit Dungeon scanline in O(width) using hoisted torch and ember states.
fn synthesize_torchlit_dungeon_row(
    tables: &TorchlitDungeonTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = shade_torchlit_dungeon_pixel(tables.u[x], tables.sx[x], v, frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one Rain on Glass scanline in O(width) using hoisted bokeh and rain streak tables.
fn synthesize_rain_on_glass_row(
    tables: &RainOnGlassTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = shade_rain_on_glass_pixel(tables.u[x], tables.sx[x], v, frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one Koi Pond scanline in O(width) using hoisted ripple, koi, and lily pad tables.
fn synthesize_koi_pond_row(tables: &KoiPondTables, v: f32, width: usize, row: &mut RgbRow) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = shade_koi_pond_pixel(tables.u[x], tables.sx[x], v, frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one Solar Eclipse scanline in O(width) using hoisted corona and dust mote tables.
fn synthesize_solar_eclipse_row(
    tables: &SolarEclipseTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = shade_solar_eclipse_pixel(tables.sx[x], v, frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one Neon Skyline scanline in O(width) using hoisted skyline and traffic tables.
fn synthesize_neon_skyline_row(
    tables: &NeonSkylineTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = shade_neon_skyline_pixel(tables.sx[x], v, frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one Campfire Night scanline in O(width) using hoisted firelight and ember tables.
fn synthesize_campfire_night_row(
    tables: &CampfireNightTables,
    v: f32,
    width: usize,
    row: &mut RgbRow,
) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = shade_campfire_night_pixel(tables.sx[x], v, frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
    }
}

/// Synthesizes one scanline in O(width) using a hoisted coordinate table and per-pixel shader closure.
#[inline]
fn synthesize_coord_row<F>(
    tables: &CoordFrameTables<F>,
    width: usize,
    row: &mut RgbRow,
    shade: impl Fn(f32, &F) -> (f32, f32, f32),
) {
    let frame = &tables.frame;
    for x in 0..width {
        let rgb = shade(tables.coord[x], frame);
        row.r[x] = rgb.0;
        row.g[x] = rgb.1;
        row.b[x] = rgb.2;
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
        corridor_map_cell, render_ambient_frame_packed_impl, render_ambient_nv12_planes_impl,
        sample_corridor_path,
    };

    #[test]
    fn corridor_crawl_patrol_spline_stays_strictly_inside_open_corridor_tiles() {
        for step in 0..1_000 {
            let loop_t = (step as f32) / 1_000.0;
            let (x, y) = sample_corridor_path(loop_t);
            assert!(
                (1.15..=14.85).contains(&x) && (1.15..=14.85).contains(&y),
                "patrol path exited interior corridor bounds at step {step}: ({x}, {y})"
            );
            let cell = corridor_map_cell(x.floor() as i32, y.floor() as i32);
            assert_eq!(
                cell, 0,
                "patrol path entered solid wall cell {cell} at step {step}: ({x}, {y})"
            );
        }
    }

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
