use std::f32::consts::{PI, TAU};

use gpui::{
    Background, Bounds, Hsla, PathBuilder, Pixels, Window, fill, linear_color_stop,
    linear_gradient, point, px, rgba,
};
use owo_mux_core::{
    AMBIENT_PHASE_SPEED, AmbientEventKind, AmbientLayerKind, AmbientParticleMotion,
    AmbientSliverState, CustomAmbientSpec, ThemeColors, VectorAmbientPreset,
};

/// Millisecond wrap period (1 hour) preventing single-precision phase drift during long sessions.
const PHASE_WRAP_MS: u64 = 3_600_000;
/// Number of polygonal segments approximating each crisp Retina vector dot/halo circle.
const CIRCLE_SEGMENTS: usize = 16;
/// Minimum logical viewport width or height below which vector painting safely no-ops.
const MIN_VIEWPORT_EXTENT_PX: f32 = 2.0;

/// 24-bit `0xRRGGBB` color paired with normalized `[0.0, 1.0]` opacity for GPUI vector painting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RgbaColor {
    /// 24-bit RGB color (`0xRRGGBB`).
    pub(crate) rgb: u32,
    /// Normalized opacity clamped to `[0.0, 1.0]`.
    pub(crate) alpha: f32,
}

impl RgbaColor {
    /// Constructs an `RgbaColor` from a 24-bit RGB integer and normalized alpha.
    #[inline]
    pub(crate) fn new(rgb: u32, alpha: f32) -> Self {
        Self {
            rgb: rgb & 0x00FF_FFFF,
            alpha: alpha.clamp(0.0, 1.0),
        }
    }

    /// Packs `(rgb, alpha)` into a GPUI `Hsla` color.
    #[inline]
    fn to_hsla(self) -> Hsla {
        let alpha_u8 = (self.alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
        rgba(((self.rgb & 0x00FF_FFFF) << 8) | alpha_u8).into()
    }
}

/// Two-stop linear gradient background painted natively on Metal by GPUI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VectorGradient {
    /// Gradient angle in CSS degrees (`0.0` = bottom-to-top, `180.0` = top-to-bottom).
    pub(crate) angle_deg: f32,
    /// Color at stop `0.0`.
    pub(crate) start: RgbaColor,
    /// Color at stop `1.0`.
    pub(crate) end: RgbaColor,
}

impl VectorGradient {
    /// Builds a GPUI `Background` linear gradient.
    #[inline]
    fn to_background(self) -> Background {
        linear_gradient(
            self.angle_deg,
            linear_color_stop(self.start.to_hsla(), 0.0),
            linear_color_stop(self.end.to_hsla(), 1.0),
        )
    }
}

/// Logical-pixel 2D point relative to the Ambient Top Bar canvas origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VectorPoint {
    /// Horizontal offset in logical pixels from the canvas left edge.
    pub(crate) x: f32,
    /// Vertical offset in logical pixels from the canvas top edge.
    pub(crate) y: f32,
}

impl VectorPoint {
    /// Constructs a local logical-pixel point.
    #[inline]
    pub(crate) const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// One vector path command fed directly into `gpui::PathBuilder`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum VectorSegment {
    /// Starts a new sub-path at the given point.
    MoveTo(VectorPoint),
    /// Appends a straight line segment.
    LineTo(VectorPoint),
    /// Appends a quadratic Bezier curve with one control point.
    QuadTo {
        /// Quadratic Bezier control point.
        ctrl: VectorPoint,
        /// Curve endpoint.
        to: VectorPoint,
    },
    /// Closes the current sub-path.
    Close,
}

/// Closed vector path painted with `PathBuilder::fill()` using a linear gradient.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VectorFillPath {
    /// Path geometry commands in local canvas coordinates.
    pub(crate) segments: Vec<VectorSegment>,
    /// Linear-gradient fill paint.
    pub(crate) gradient: VectorGradient,
}

/// Stroked vector path painted with `PathBuilder::stroke(px(width_px))`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VectorStrokePath {
    /// Path geometry commands in local canvas coordinates.
    pub(crate) segments: Vec<VectorSegment>,
    /// Stroke width in logical pixels (anti-aliased at Retina DPI).
    pub(crate) width_px: f32,
    /// Stroke color and opacity.
    pub(crate) color: RgbaColor,
    /// Optional `[dash_len, gap_len]` dash pattern in logical pixels.
    pub(crate) dash_px: Option<[f32; 2]>,
}

/// Crisp vector disc painted as a tessellated filled circle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VectorCircle {
    /// Circle center in local canvas coordinates.
    pub(crate) center: VectorPoint,
    /// Circle radius in logical pixels.
    pub(crate) radius_px: f32,
    /// Fill color and opacity.
    pub(crate) color: RgbaColor,
}

/// Horizontal band slice painted as a full-width linear gradient quad for multi-stop custom specs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VectorGradientBand {
    /// Normalized top fraction in `[0.0, 1.0]`.
    pub(crate) y0_frac: f32,
    /// Normalized bottom fraction in `[0.0, 1.0]`.
    pub(crate) y1_frac: f32,
    /// Vertical gradient across this band.
    pub(crate) gradient: VectorGradient,
}

/// Complete, pure, deterministic high-DPI vector scene for one frame of the 56 px Ambient Top Bar.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AmbientVectorScene {
    /// Base full-bleed backdrop gradient.
    pub(crate) backdrop: VectorGradient,
    /// Optional multi-stop vertical gradient bands overriding `backdrop` for custom specs.
    pub(crate) backdrop_bands: Vec<VectorGradientBand>,
    /// Translucent filled ribbons, atmospheric glows, and envelopes painted behind strokes.
    pub(crate) fills: Vec<VectorFillPath>,
    /// Anti-aliased vector strokes (curves, contours, hairlines, arcs, graticules).
    pub(crate) strokes: Vec<VectorStrokePath>,
    /// Crisp vector nodes, orbital jewels, and scan cursors painted above strokes.
    pub(crate) circles: Vec<VectorCircle>,
}

/// Resolved theme and telemetry-state parameters driving every built-in vector preset.
#[derive(Debug, Clone, Copy)]
struct VectorStyleContext {
    /// Card background top color (`bg_window`).
    bg_window: u32,
    /// Card background bottom color (`bg_panel`).
    bg_panel: u32,
    /// Subtle structural hairline color (`border_subtle`).
    border_subtle: u32,
    /// Secondary highlight border color (`border_accent`).
    border_accent: u32,
    /// Active telemetry state primary RGB (`0xRRGGBB`).
    state_primary: u32,
    /// Theme primary accent RGB (`accent_primary`).
    accent: u32,
    /// `true` when `bg_window` has light-theme luminance (`> 0.5`).
    is_light_theme: bool,
    /// State-modulated time coordinate in radians.
    t: f32,
    /// State-modulated vertical amplitude factor.
    amp: f32,
    /// State-modulated opacity/energy intensity scalar.
    intensity: f32,
}

impl VectorStyleContext {
    /// Resolves semantic colors and motion dynamics strictly from `ThemeColors` and telemetry `state`.
    fn resolve(colors: &ThemeColors, state: &str, phase_ms: u64) -> Self {
        let (bg_rgb, state_rgb, accent_rgb) = AmbientSliverState::state_palette_rgb(state, colors);
        let bg_luma = (0.299 * f32::from(bg_rgb[0])
            + 0.587 * f32::from(bg_rgb[1])
            + 0.114 * f32::from(bg_rgb[2]))
            / 255.0;
        let (speed, amp, intensity) = match state.as_bytes() {
            b"thinking" => (1.15_f32, 0.22_f32, 0.78_f32),
            b"working" => (1.45_f32, 0.27_f32, 0.88_f32),
            b"happy" => (1.05_f32, 0.24_f32, 0.84_f32),
            b"alert" => (1.85_f32, 0.30_f32, 0.96_f32),
            b"sleeping" => (0.25_f32, 0.10_f32, 0.40_f32),
            _ => (0.58_f32, 0.18_f32, 0.64_f32),
        };
        let t = ((phase_ms % PHASE_WRAP_MS) as f32) * AMBIENT_PHASE_SPEED * speed;
        Self {
            bg_window: colors.bg_window,
            bg_panel: colors.bg_panel,
            border_subtle: colors.border_subtle,
            border_accent: colors.border_accent,
            state_primary: pack_rgb(state_rgb),
            accent: pack_rgb(accent_rgb),
            is_light_theme: bg_luma > 0.5,
            t,
            amp,
            intensity,
        }
    }

    /// Returns a contrast-calibrated stroke opacity suited to both dark and light themes.
    #[inline]
    fn stroke_alpha(&self, base: f32) -> f32 {
        let theme_boost = if self.is_light_theme { 1.15 } else { 1.0 };
        (base * self.intensity * theme_boost).clamp(0.06, 0.95)
    }

    /// Returns a contrast-calibrated soft fill opacity suited to both dark and light themes.
    #[inline]
    fn fill_alpha(&self, base: f32) -> f32 {
        let theme_scale = if self.is_light_theme { 0.78 } else { 1.0 };
        (base * self.intensity * theme_scale).clamp(0.02, 0.42)
    }
}

/// Packs an `[r, g, b]` triplet into a `0xRRGGBB` integer.
#[inline]
const fn pack_rgb(rgb: [u8; 3]) -> u32 {
    ((rgb[0] as u32) << 16) | ((rgb[1] as u32) << 8) | (rgb[2] as u32)
}

/// Linearly blends two `0xRRGGBB` colors by `t` in `[0.0, 1.0]`.
#[inline]
fn blend_rgb(a: u32, b: u32, t: f32) -> u32 {
    let k = t.clamp(0.0, 1.0);
    let inv = 1.0 - k;
    let r = (((a >> 16) & 0xFF) as f32 * inv + ((b >> 16) & 0xFF) as f32 * k).round() as u32;
    let g = (((a >> 8) & 0xFF) as f32 * inv + ((b >> 8) & 0xFF) as f32 * k).round() as u32;
    let bl = ((a & 0xFF) as f32 * inv + (b & 0xFF) as f32 * k).round() as u32;
    ((r.min(255)) << 16) | ((g.min(255)) << 8) | bl.min(255)
}

/// Synthesizes a smooth quadratic-Bezier open curve passing through midpoints of `samples`.
fn smooth_open_curve(samples: &[VectorPoint]) -> Vec<VectorSegment> {
    if samples.len() < 2 {
        return Vec::new();
    }
    let mut segments = Vec::with_capacity(samples.len() + 1);
    segments.push(VectorSegment::MoveTo(samples[0]));
    if samples.len() == 2 {
        segments.push(VectorSegment::LineTo(samples[1]));
        return segments;
    }
    for index in 1..samples.len() - 1 {
        let ctrl = samples[index];
        let next = samples[index + 1];
        let mid = VectorPoint::new((ctrl.x + next.x) * 0.5, (ctrl.y + next.y) * 0.5);
        segments.push(VectorSegment::QuadTo { ctrl, to: mid });
    }
    segments.push(VectorSegment::LineTo(samples[samples.len() - 1]));
    segments
}

/// Synthesizes a closed area ribbon beneath `samples` down to `baseline_y`.
fn smooth_area_under_curve(samples: &[VectorPoint], baseline_y: f32) -> Vec<VectorSegment> {
    if samples.len() < 2 {
        return Vec::new();
    }
    let mut segments = smooth_open_curve(samples);
    let last = samples[samples.len() - 1];
    let first = samples[0];
    segments.push(VectorSegment::LineTo(VectorPoint::new(last.x, baseline_y)));
    segments.push(VectorSegment::LineTo(VectorPoint::new(
        first.x, baseline_y,
    )));
    segments.push(VectorSegment::Close);
    segments
}

/// Synthesizes one deterministic high-DPI vector scene for either a built-in `VectorAmbientPreset` or a `CustomAmbientSpec`.
pub(crate) fn synthesize_ambient_vector_scene(
    preset: VectorAmbientPreset,
    custom_spec: Option<&CustomAmbientSpec>,
    colors: &ThemeColors,
    ambient_state: &str,
    width_px: f32,
    height_px: f32,
    phase_ms: u64,
) -> AmbientVectorScene {
    let w = width_px.max(0.0);
    let h = height_px.max(0.0);
    if let Some(spec) = custom_spec {
        return synthesize_custom_vector_scene(spec, colors, w, h, phase_ms);
    }

    let ctx = VectorStyleContext::resolve(colors, ambient_state, phase_ms);
    let backdrop = VectorGradient {
        angle_deg: 180.0,
        start: RgbaColor::new(ctx.bg_window, 1.0),
        end: RgbaColor::new(blend_rgb(ctx.bg_window, ctx.bg_panel, 0.72), 1.0),
    };
    let mut scene = AmbientVectorScene {
        backdrop,
        backdrop_bands: Vec::new(),
        fills: Vec::new(),
        strokes: Vec::new(),
        circles: Vec::new(),
    };
    if w < MIN_VIEWPORT_EXTENT_PX || h < MIN_VIEWPORT_EXTENT_PX {
        return scene;
    }

    match preset {
        VectorAmbientPreset::HarmonicRibbons => build_harmonic_ribbons(&ctx, w, h, &mut scene),
        VectorAmbientPreset::TopographicIsolines => {
            build_topographic_isolines(&ctx, w, h, &mut scene);
        }
        VectorAmbientPreset::ConstellationTelemetry => {
            build_constellation_telemetry(&ctx, w, h, &mut scene);
        }
        VectorAmbientPreset::PrecisionOscilloscope => {
            build_precision_oscilloscope(&ctx, w, h, &mut scene);
        }
        VectorAmbientPreset::ArchitecturalHorizon => {
            build_architectural_horizon(&ctx, w, h, &mut scene);
        }
        VectorAmbientPreset::WatchmakerOrbitalArcs => {
            build_watchmaker_orbital_arcs(&ctx, w, h, &mut scene);
        }
    }
    scene
}

/// Parameter bundle for one harmonic sine ribbon layer.
struct RibbonSpec {
    /// Normalized vertical center anchor in `[0.0, 1.0]`.
    y_anchor: f32,
    /// Primary spatial wave frequency.
    freq1: f32,
    /// Secondary harmonic spatial frequency offset.
    freq2: f32,
    /// Temporal phase speed multiplier.
    speed: f32,
    /// Static initial phase offset in radians.
    phase_off: f32,
    /// 24-bit `0xRRGGBB` ribbon tint color.
    color: u32,
    /// Base top-edge translucent fill opacity.
    fill_base: f32,
    /// Crest hairline stroke width in logical pixels.
    stroke_w: f32,
}

/// Builds `HarmonicRibbons`: 3 layered smooth bezier sine ribbons with subtle vertical gradient fills and crisp crests.
fn build_harmonic_ribbons(
    ctx: &VectorStyleContext,
    w: f32,
    h: f32,
    scene: &mut AmbientVectorScene,
) {
    let samples_count = 32usize;
    let ribbon_specs = [
        RibbonSpec {
            y_anchor: 0.62,
            freq1: 0.95,
            freq2: 1.15,
            speed: 0.55,
            phase_off: 0.0,
            color: blend_rgb(ctx.state_primary, ctx.border_accent, 0.35),
            fill_base: 0.22,
            stroke_w: 0.95,
        },
        RibbonSpec {
            y_anchor: 0.52,
            freq1: 1.35,
            freq2: 0.85,
            speed: -0.78,
            phase_off: 1.9,
            color: ctx.state_primary,
            fill_base: 0.28,
            stroke_w: 1.15,
        },
        RibbonSpec {
            y_anchor: 0.44,
            freq1: 1.75,
            freq2: 0.62,
            speed: 1.05,
            phase_off: 3.7,
            color: blend_rgb(ctx.accent, ctx.state_primary, 0.28),
            fill_base: 0.26,
            stroke_w: 1.45,
        },
    ];

    for spec in ribbon_specs {
        let mut pts = Vec::with_capacity(samples_count + 1);
        for step in 0..=samples_count {
            let frac = step as f32 / samples_count as f32;
            let x = -4.0 + frac * (w + 8.0);
            let wave = (frac * TAU * spec.freq1 + ctx.t * spec.speed + spec.phase_off).sin() * 0.65
                + (frac * TAU * (spec.freq1 + spec.freq2) - ctx.t * spec.speed * 0.62
                    + spec.phase_off * 1.4)
                    .sin()
                    * 0.35;
            let y = h * (spec.y_anchor + wave * ctx.amp * 0.72);
            pts.push(VectorPoint::new(x, y));
        }

        scene.fills.push(VectorFillPath {
            segments: smooth_area_under_curve(&pts, h + 2.0),
            gradient: VectorGradient {
                angle_deg: 180.0,
                start: RgbaColor::new(spec.color, ctx.fill_alpha(spec.fill_base)),
                end: RgbaColor::new(spec.color, 0.0),
            },
        });
        scene.strokes.push(VectorStrokePath {
            segments: smooth_open_curve(&pts),
            width_px: spec.stroke_w,
            color: RgbaColor::new(spec.color, ctx.stroke_alpha(0.82)),
            dash_px: None,
        });
    }
}

/// Builds `TopographicIsolines`: 6 drifting machined elevation contour curves with an accented index contour.
fn build_topographic_isolines(
    ctx: &VectorStyleContext,
    w: f32,
    h: f32,
    scene: &mut AmbientVectorScene,
) {
    let contour_count = 6usize;
    let samples_count = 36usize;
    let secondary_color = blend_rgb(ctx.border_subtle, ctx.state_primary, 0.55);

    for layer in 0..contour_count {
        let layer_frac = (layer as f32 + 0.5) / contour_count as f32;
        let is_index = layer == 2;
        let is_major = layer == 4;
        let mut pts = Vec::with_capacity(samples_count + 1);
        let mut peak_pt = VectorPoint::new(w * 0.5, h * 0.5);
        let mut min_y = f32::INFINITY;

        for step in 0..=samples_count {
            let u = step as f32 / samples_count as f32;
            let x = -4.0 + u * (w + 8.0);
            let ridge_a = (u * TAU * 1.25 + ctx.t * 0.55 + layer_frac * 2.1).sin();
            let ridge_b = (u * TAU * 2.60 - ctx.t * 0.38 + layer_frac * 4.2).cos();
            let ridge_c = (u * TAU * 0.65 + ctx.t * 0.24 - layer_frac * 1.3).sin();
            let elevation = (ridge_a * 0.52 + ridge_b * 0.28 + ridge_c * 0.20) * ctx.amp * 0.85;
            let base_y = 0.14 + layer_frac * 0.72;
            let y = h * (base_y + elevation);
            let pt = VectorPoint::new(x, y);
            if is_index && u > 0.12 && u < 0.88 && y < min_y {
                min_y = y;
                peak_pt = pt;
            }
            pts.push(pt);
        }

        let (color, width_px, alpha_base) = if is_index {
            (ctx.accent, 1.45, 0.90)
        } else if is_major {
            (ctx.state_primary, 1.10, 0.72)
        } else {
            (secondary_color, 0.80, 0.48)
        };

        scene.strokes.push(VectorStrokePath {
            segments: smooth_open_curve(&pts),
            width_px,
            color: RgbaColor::new(color, ctx.stroke_alpha(alpha_base)),
            dash_px: None,
        });

        if is_index {
            scene.circles.push(VectorCircle {
                center: peak_pt,
                radius_px: 4.0,
                color: RgbaColor::new(ctx.accent, ctx.fill_alpha(0.28)),
            });
            scene.circles.push(VectorCircle {
                center: peak_pt,
                radius_px: 1.75,
                color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.95)),
            });
        }
    }
}

/// Builds `ConstellationTelemetry`: geometric agent nodes, distance-attenuated hairlines, and activity pulses.
fn build_constellation_telemetry(
    ctx: &VectorStyleContext,
    w: f32,
    h: f32,
    scene: &mut AmbientVectorScene,
) {
    let node_count = 12usize;
    let mut nodes = Vec::with_capacity(node_count);

    for idx in 0..node_count {
        let f = idx as f32;
        let base_u = (f + 0.5) / node_count as f32;
        let base_v = 0.24 + 0.52 * ((f * 1.618_034).fract());
        let orbit_x = (ctx.t * (0.45 + 0.08 * (idx % 4) as f32) + f * 1.37).sin() * 0.032 * w;
        let orbit_y =
            (ctx.t * (0.62 + 0.09 * (idx % 3) as f32) + f * 2.13).cos() * (ctx.amp * 0.55) * h;
        let x = (base_u * w + orbit_x).clamp(6.0, (w - 6.0).max(6.0));
        let y = (base_v * h + orbit_y).clamp(7.0, (h - 7.0).max(7.0));
        let is_hub = idx % 4 == 1;
        nodes.push((VectorPoint::new(x, y), is_hub));
    }

    let max_link_dist = (w * 0.21).max(72.0);
    let mut pulse_edges = 0usize;
    for i in 0..nodes.len() {
        for j in (i + 1)..nodes.len() {
            let a = nodes[i].0;
            let b = nodes[j].0;
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > max_link_dist || dist < 1.0 {
                continue;
            }
            let proximity = 1.0 - (dist / max_link_dist);
            let hub_edge = nodes[i].1 || nodes[j].1;
            let edge_color = if hub_edge {
                blend_rgb(ctx.state_primary, ctx.accent, 0.45)
            } else {
                ctx.state_primary
            };
            scene.strokes.push(VectorStrokePath {
                segments: vec![VectorSegment::MoveTo(a), VectorSegment::LineTo(b)],
                width_px: if hub_edge { 1.05 } else { 0.80 },
                color: RgbaColor::new(edge_color, ctx.stroke_alpha(0.18 + proximity * 0.56)),
                dash_px: None,
            });

            if hub_edge && pulse_edges < 3 {
                let travel = (ctx.t * 0.42 + pulse_edges as f32 * 0.37).fract().abs();
                let px_pos = a.x + dx * travel;
                let py_pos = a.y + dy * travel;
                scene.circles.push(VectorCircle {
                    center: VectorPoint::new(px_pos, py_pos),
                    radius_px: 1.5,
                    color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.90)),
                });
                pulse_edges += 1;
            }
        }
    }

    for (idx, (pos, is_hub)) in nodes.into_iter().enumerate() {
        let pulse = 0.5 + 0.5 * (ctx.t * 1.45 + idx as f32 * 0.9).sin();
        let color = if is_hub {
            ctx.accent
        } else {
            ctx.state_primary
        };
        let halo_r = if is_hub {
            3.8 + pulse * 2.2
        } else {
            2.6 + pulse * 1.2
        };
        let core_r = if is_hub { 2.0 + pulse * 0.5 } else { 1.45 };
        scene.circles.push(VectorCircle {
            center: pos,
            radius_px: halo_r,
            color: RgbaColor::new(color, ctx.fill_alpha(0.24 + pulse * 0.14)),
        });
        scene.circles.push(VectorCircle {
            center: pos,
            radius_px: core_r,
            color: RgbaColor::new(color, ctx.stroke_alpha(0.92)),
        });
    }
}

/// Builds `PrecisionOscilloscope`: calibrated graticule, translucent envelope fill, dual vector traces, and live cursor.
fn build_precision_oscilloscope(
    ctx: &VectorStyleContext,
    w: f32,
    h: f32,
    scene: &mut AmbientVectorScene,
) {
    let mid_y = h * 0.5;
    let graticule_color = blend_rgb(ctx.border_subtle, ctx.state_primary, 0.25);

    scene.strokes.push(VectorStrokePath {
        segments: vec![
            VectorSegment::MoveTo(VectorPoint::new(0.0, mid_y)),
            VectorSegment::LineTo(VectorPoint::new(w, mid_y)),
        ],
        width_px: 0.75,
        color: RgbaColor::new(graticule_color, ctx.stroke_alpha(0.36)),
        dash_px: Some([4.0, 4.0]),
    });

    let tick_step = 56.0_f32;
    let tick_count = (w / tick_step).floor() as usize;
    for tick in 1..=tick_count {
        let x = tick as f32 * tick_step;
        let half_tick = if tick % 2 == 0 { 4.5 } else { 2.5 };
        scene.strokes.push(VectorStrokePath {
            segments: vec![
                VectorSegment::MoveTo(VectorPoint::new(x, mid_y - half_tick)),
                VectorSegment::LineTo(VectorPoint::new(x, mid_y + half_tick)),
            ],
            width_px: 0.75,
            color: RgbaColor::new(graticule_color, ctx.stroke_alpha(0.34)),
            dash_px: None,
        });
    }

    let samples_count = 56usize;
    let mut primary_pts = Vec::with_capacity(samples_count + 1);
    let mut ghost_pts = Vec::with_capacity(samples_count + 1);
    let max_deflection = h * (0.14 + ctx.amp * 1.05).min(0.41);

    for step in 0..=samples_count {
        let u = step as f32 / samples_count as f32;
        let x = u * w;
        let window_env = (u * PI).sin().max(0.0).powf(0.65);
        let packet_center = 0.5 + 0.28 * (ctx.t * 0.52).sin();
        let packet_dist = u - packet_center;
        let packet = 0.35 + 0.65 * (-packet_dist * packet_dist * 16.0).exp();
        let carrier = (u * TAU * 4.5 - ctx.t * 2.1).sin() * 0.64
            + (u * TAU * 9.0 + ctx.t * 1.4).sin() * 0.24
            + (u * TAU * 14.0 - ctx.t * 2.9).cos() * 0.12;
        let y_primary = mid_y + carrier * window_env * packet * max_deflection;
        primary_pts.push(VectorPoint::new(x, y_primary));

        let ghost_carrier = (u * TAU * 3.5 - ctx.t * 1.55 + 0.9).sin() * 0.70
            + (u * TAU * 7.0 + ctx.t * 1.05).cos() * 0.30;
        let y_ghost = mid_y + ghost_carrier * window_env * packet * max_deflection * 0.68;
        ghost_pts.push(VectorPoint::new(x, y_ghost));
    }

    scene.fills.push(VectorFillPath {
        segments: smooth_area_under_curve(&primary_pts, mid_y),
        gradient: VectorGradient {
            angle_deg: 180.0,
            start: RgbaColor::new(ctx.accent, ctx.fill_alpha(0.24)),
            end: RgbaColor::new(ctx.state_primary, 0.02),
        },
    });
    scene.strokes.push(VectorStrokePath {
        segments: smooth_open_curve(&ghost_pts),
        width_px: 0.95,
        color: RgbaColor::new(ctx.state_primary, ctx.stroke_alpha(0.54)),
        dash_px: None,
    });
    scene.strokes.push(VectorStrokePath {
        segments: smooth_open_curve(&primary_pts),
        width_px: 1.55,
        color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.92)),
        dash_px: None,
    });

    let scan_idx = (((ctx.t * 0.22).fract().abs()) * samples_count as f32)
        .round()
        .clamp(0.0, samples_count as f32) as usize;
    let scan_pt = primary_pts[scan_idx];
    scene.circles.push(VectorCircle {
        center: scan_pt,
        radius_px: 4.5,
        color: RgbaColor::new(ctx.accent, ctx.fill_alpha(0.30)),
    });
    scene.circles.push(VectorCircle {
        center: scan_pt,
        radius_px: 2.0,
        color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.98)),
    });
}

/// Builds `ArchitecturalHorizon`: vanishing-point perspective floor grid beneath a warm accent horizon line.
fn build_architectural_horizon(
    ctx: &VectorStyleContext,
    w: f32,
    h: f32,
    scene: &mut AmbientVectorScene,
) {
    let horizon_y = h * 0.42;
    let vp_x = w * (0.5 + 0.08 * (ctx.t * 0.42).sin());
    let vp = VectorPoint::new(vp_x, horizon_y);

    scene.fills.push(VectorFillPath {
        segments: vec![
            VectorSegment::MoveTo(VectorPoint::new(0.0, 0.0)),
            VectorSegment::LineTo(VectorPoint::new(w, 0.0)),
            VectorSegment::LineTo(VectorPoint::new(w, horizon_y)),
            VectorSegment::LineTo(VectorPoint::new(0.0, horizon_y)),
            VectorSegment::Close,
        ],
        gradient: VectorGradient {
            angle_deg: 180.0,
            start: RgbaColor::new(ctx.accent, 0.0),
            end: RgbaColor::new(ctx.accent, ctx.fill_alpha(0.24)),
        },
    });

    let grid_color = blend_rgb(ctx.state_primary, ctx.border_subtle, 0.35);
    let ray_count = 11isize;
    let half_rays = ray_count / 2;
    for idx in -half_rays..=half_rays {
        let frac = idx as f32 / half_rays as f32;
        let bottom_x = vp_x + frac * w * 0.85;
        let center_weight = 1.0 - frac.abs() * 0.55;
        scene.strokes.push(VectorStrokePath {
            segments: vec![
                VectorSegment::MoveTo(vp),
                VectorSegment::LineTo(VectorPoint::new(bottom_x, h + 2.0)),
            ],
            width_px: 0.85,
            color: RgbaColor::new(grid_color, ctx.stroke_alpha(0.22 + 0.34 * center_weight)),
            dash_px: None,
        });
    }

    let depth_lines = 5usize;
    let scroll = (ctx.t * 0.32).fract().abs();
    for line in 0..depth_lines {
        let z = ((line as f32 + scroll) / depth_lines as f32).clamp(0.0, 1.0);
        let y = horizon_y + (h - horizon_y) * (z * z);
        scene.strokes.push(VectorStrokePath {
            segments: vec![
                VectorSegment::MoveTo(VectorPoint::new(0.0, y)),
                VectorSegment::LineTo(VectorPoint::new(w, y)),
            ],
            width_px: 0.75 + z * 0.35,
            color: RgbaColor::new(grid_color, ctx.stroke_alpha(0.16 + z * 0.44)),
            dash_px: None,
        });
    }

    scene.strokes.push(VectorStrokePath {
        segments: vec![
            VectorSegment::MoveTo(VectorPoint::new(0.0, horizon_y)),
            VectorSegment::LineTo(VectorPoint::new(w, horizon_y)),
        ],
        width_px: 1.50,
        color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.92)),
        dash_px: None,
    });
    scene.circles.push(VectorCircle {
        center: vp,
        radius_px: 4.0,
        color: RgbaColor::new(ctx.accent, ctx.fill_alpha(0.32)),
    });
    scene.circles.push(VectorCircle {
        center: vp,
        radius_px: 1.65,
        color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.95)),
    });
}

/// Builds an elliptical arc polyline from `start_angle` to `end_angle` around `(cx, cy)`.
fn elliptical_arc_segments(
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    start_angle: f32,
    end_angle: f32,
    steps: usize,
) -> Vec<VectorSegment> {
    let count = steps.max(4);
    let mut segments = Vec::with_capacity(count + 1);
    for step in 0..=count {
        let frac = step as f32 / count as f32;
        let angle = start_angle + (end_angle - start_angle) * frac;
        let pt = VectorPoint::new(cx + rx * angle.cos(), cy + ry * angle.sin());
        if step == 0 {
            segments.push(VectorSegment::MoveTo(pt));
        } else {
            segments.push(VectorSegment::LineTo(pt));
        }
    }
    segments
}

/// Builds `WatchmakerOrbitalArcs`: machined concentric elliptical tracks, dashed calibration ring, sweeping arcs, and orbital jewels.
fn build_watchmaker_orbital_arcs(
    ctx: &VectorStyleContext,
    w: f32,
    h: f32,
    scene: &mut AmbientVectorScene,
) {
    let cx = w * 0.5;
    let cy = h * 0.5;
    let max_rx = (w * 0.44).max(36.0);
    let max_ry = (h * 0.44).max(10.0);
    let track_color = blend_rgb(ctx.border_subtle, ctx.state_primary, 0.45);

    let ring_scales: [(f32, Option<[f32; 2]>, f32); 4] = [
        (0.34, None, 0.38),
        (0.56, Some([4.0, 4.0]), 0.44),
        (0.78, None, 0.42),
        (1.00, None, 0.34),
    ];
    for (scale, dash_px, alpha) in ring_scales {
        let rx = max_rx * scale;
        let ry = max_ry * scale;
        let mut segments = elliptical_arc_segments(cx, cy, rx, ry, 0.0, TAU, 48);
        segments.push(VectorSegment::Close);
        scene.strokes.push(VectorStrokePath {
            segments,
            width_px: 0.85,
            color: RgbaColor::new(track_color, ctx.stroke_alpha(alpha)),
            dash_px,
        });
    }

    for tick in 0..12usize {
        let angle = (tick as f32 / 12.0) * TAU;
        let inner = if tick % 3 == 0 { 0.86 } else { 0.92 };
        let p0 = VectorPoint::new(
            cx + max_rx * inner * angle.cos(),
            cy + max_ry * inner * angle.sin(),
        );
        let p1 = VectorPoint::new(cx + max_rx * angle.cos(), cy + max_ry * angle.sin());
        scene.strokes.push(VectorStrokePath {
            segments: vec![VectorSegment::MoveTo(p0), VectorSegment::LineTo(p1)],
            width_px: if tick % 3 == 0 { 1.10 } else { 0.75 },
            color: RgbaColor::new(track_color, ctx.stroke_alpha(0.48)),
            dash_px: None,
        });
    }

    let sweep_specs: [(f32, f32, f32, u32, f32); 3] = [
        (0.34, 1.05, 1.45, ctx.state_primary, 1.25),
        (0.56, -0.68, 1.20, ctx.accent, 1.55),
        (0.78, 0.42, 0.95, ctx.state_primary, 1.15),
    ];
    for (idx, (scale, speed, span, color, stroke_w)) in sweep_specs.into_iter().enumerate() {
        let rx = max_rx * scale;
        let ry = max_ry * scale;
        let start = ctx.t * speed + idx as f32 * 2.1;
        let end = start + span;
        scene.strokes.push(VectorStrokePath {
            segments: elliptical_arc_segments(cx, cy, rx, ry, start, end, 24),
            width_px: stroke_w,
            color: RgbaColor::new(color, ctx.stroke_alpha(0.90)),
            dash_px: None,
        });

        let tip_angle = if speed >= 0.0 { end } else { start };
        let tip = VectorPoint::new(cx + rx * tip_angle.cos(), cy + ry * tip_angle.sin());
        scene.circles.push(VectorCircle {
            center: tip,
            radius_px: 3.6,
            color: RgbaColor::new(color, ctx.fill_alpha(0.28)),
        });
        scene.circles.push(VectorCircle {
            center: tip,
            radius_px: 1.75,
            color: RgbaColor::new(color, ctx.stroke_alpha(0.96)),
        });
    }

    scene.strokes.push(VectorStrokePath {
        segments: vec![
            VectorSegment::MoveTo(VectorPoint::new(cx - 5.0, cy)),
            VectorSegment::LineTo(VectorPoint::new(cx + 5.0, cy)),
            VectorSegment::MoveTo(VectorPoint::new(cx, cy - 5.0)),
            VectorSegment::LineTo(VectorPoint::new(cx, cy + 5.0)),
        ],
        width_px: 0.85,
        color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.60)),
        dash_px: None,
    });
    scene.circles.push(VectorCircle {
        center: VectorPoint::new(cx, cy),
        radius_px: 1.6,
        color: RgbaColor::new(ctx.accent, ctx.stroke_alpha(0.92)),
    });
}

/// Deterministic splitmix64 step mapping `(seed, index)` into `[0.0, 1.0)`.
#[inline]
fn deterministic_unit_f32(seed: u64, salt: u64) -> f32 {
    let mut z = seed.wrapping_add(salt.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 40) as f32) / ((1u32 << 24) as f32)
}

/// Synthesizes a native high-DPI GPUI vector scene for a declarative `CustomAmbientSpec`.
fn synthesize_custom_vector_scene(
    spec: &CustomAmbientSpec,
    colors: &ThemeColors,
    w: f32,
    h: f32,
    phase_ms: u64,
) -> AmbientVectorScene {
    let first_stop = spec
        .gradient
        .first()
        .map_or(colors.bg_window, |stop| stop.color);
    let last_stop = spec
        .gradient
        .last()
        .map_or(colors.bg_panel, |stop| stop.color);
    let backdrop = VectorGradient {
        angle_deg: 180.0,
        start: RgbaColor::new(first_stop, 1.0),
        end: RgbaColor::new(last_stop, 1.0),
    };

    let mut backdrop_bands = Vec::new();
    if spec.gradient.len() >= 2 {
        for pair in spec.gradient.windows(2) {
            let y0 = pair[0].pos.clamp(0.0, 1.0);
            let y1 = pair[1].pos.clamp(y0, 1.0);
            if y1 > y0 {
                backdrop_bands.push(VectorGradientBand {
                    y0_frac: y0,
                    y1_frac: y1,
                    gradient: VectorGradient {
                        angle_deg: 180.0,
                        start: RgbaColor::new(pair[0].color, 1.0),
                        end: RgbaColor::new(pair[1].color, 1.0),
                    },
                });
            }
        }
    }

    let mut scene = AmbientVectorScene {
        backdrop,
        backdrop_bands,
        fills: Vec::new(),
        strokes: Vec::new(),
        circles: Vec::new(),
    };
    if w < MIN_VIEWPORT_EXTENT_PX || h < MIN_VIEWPORT_EXTENT_PX {
        return scene;
    }

    let t = ((phase_ms % PHASE_WRAP_MS) as f32) * AMBIENT_PHASE_SPEED * spec.speed;

    for layer in &spec.layers {
        let opacity = layer.opacity.clamp(0.0, 1.0);
        match layer.kind {
            AmbientLayerKind::Wave | AmbientLayerKind::Nebula => {
                let samples_count = 32usize;
                let mut pts = Vec::with_capacity(samples_count + 1);
                for step in 0..=samples_count {
                    let u = step as f32 / samples_count as f32;
                    let x = -4.0 + u * (w + 8.0);
                    let primary = (u * TAU * layer.frequency + t * layer.speed + layer.phase).sin();
                    let harmonic = (u * TAU * (layer.frequency * 1.7)
                        - t * layer.speed * 0.65
                        + layer.phase)
                        .cos();
                    let y = h
                        * (layer.y_center
                            + (primary * 0.72 + harmonic * 0.28) * layer.amplitude * 0.45);
                    pts.push(VectorPoint::new(x, y));
                }
                let fill_alpha = if matches!(layer.kind, AmbientLayerKind::Nebula) {
                    (opacity * 0.34).clamp(0.04, 0.45)
                } else {
                    (opacity * 0.26).clamp(0.04, 0.38)
                };
                scene.fills.push(VectorFillPath {
                    segments: smooth_area_under_curve(&pts, h + 2.0),
                    gradient: VectorGradient {
                        angle_deg: 180.0,
                        start: RgbaColor::new(layer.color, fill_alpha),
                        end: RgbaColor::new(layer.color, 0.0),
                    },
                });
                scene.strokes.push(VectorStrokePath {
                    segments: smooth_open_curve(&pts),
                    width_px: if matches!(layer.kind, AmbientLayerKind::Wave) {
                        1.4
                    } else {
                        0.9
                    },
                    color: RgbaColor::new(layer.color, (opacity * 0.85).clamp(0.10, 0.95)),
                    dash_px: None,
                });
            }
            AmbientLayerKind::Caustic => {
                let rays = 7usize;
                for ray in 0..rays {
                    let frac = (ray as f32 + 0.5) / rays as f32;
                    let sway = (t * layer.speed + ray as f32 * 1.1 + layer.phase).sin() * 0.05 * w;
                    let top_x = frac * w + sway;
                    let spread = (w / rays as f32) * 0.34;
                    let slant = (t * layer.speed * 0.5 + ray as f32).cos() * 14.0;
                        scene.fills.push(VectorFillPath {
                            segments: vec![
                                VectorSegment::MoveTo(VectorPoint::new(top_x - spread * 0.4, 0.0)),
                                VectorSegment::LineTo(VectorPoint::new(top_x + spread * 0.4, 0.0)),
                                VectorSegment::LineTo(VectorPoint::new(top_x + spread + slant, h)),
                                VectorSegment::LineTo(VectorPoint::new(top_x - spread + slant, h)),
                                VectorSegment::Close,
                            ],
                            gradient: VectorGradient {
                                angle_deg: 180.0,
                                start: RgbaColor::new(
                                    layer.color,
                                    (opacity * 0.30).clamp(0.04, 0.38),
                                ),
                                end: RgbaColor::new(layer.color, 0.0),
                            },
                        });
                }
            }
        }
    }

    for group in &spec.particles {
        let dir = if group.direction >= 0.0 {
            1.0_f32
        } else {
            -1.0_f32
        };
        let radius = (group.size * h * 0.45).clamp(1.2, 6.0);
        let alpha = group.opacity.clamp(0.08, 0.95);
        for idx in 0..group.count {
            let salt = (idx as u64).wrapping_add(1);
            let rx = deterministic_unit_f32(group.seed, salt * 3);
            let ry = deterministic_unit_f32(group.seed, salt * 3 + 1);
            let rp = deterministic_unit_f32(group.seed, salt * 3 + 2);
            let (x, y) = match group.motion {
                AmbientParticleMotion::Drift => {
                    let u = (rx + dir * t * group.speed * 0.06).rem_euclid(1.0);
                    let v = (ry + (t * 0.5 + rp * TAU).sin() * 0.06).clamp(0.1, 0.9);
                    (u * w, v * h)
                }
                AmbientParticleMotion::Swim => {
                    let u = (rx + dir * t * group.speed * 0.12).rem_euclid(1.0);
                    let v = (ry + (t * 1.4 + rp * TAU).sin() * 0.10).clamp(0.14, 0.86);
                    (u * w, v * h)
                }
                AmbientParticleMotion::Float => {
                    let u = (rx + (t * 0.7 + rp * TAU).sin() * 0.04).rem_euclid(1.0);
                    let v = (ry - t * group.speed * 0.10).rem_euclid(1.0);
                    (u * w, v * h)
                }
            };
            let pos = VectorPoint::new(x, y);
            scene.circles.push(VectorCircle {
                center: pos,
                radius_px: radius,
                color: RgbaColor::new(group.color, alpha),
            });
            if matches!(group.motion, AmbientParticleMotion::Swim) {
                let tail = VectorPoint::new(x - dir * radius * 2.4, y);
                scene.strokes.push(VectorStrokePath {
                    segments: vec![VectorSegment::MoveTo(pos), VectorSegment::LineTo(tail)],
                    width_px: (radius * 0.7).max(1.0),
                    color: RgbaColor::new(group.color, alpha * 0.65),
                    dash_px: None,
                });
            }
        }
    }

    for event in &spec.events {
        let period = event.period_ms.max(1);
        let local_ms = phase_ms.wrapping_add(event.offset_ms) % period;
        if local_ms > event.duration_ms || event.duration_ms == 0 {
            continue;
        }
        let progress = local_ms as f32 / event.duration_ms as f32;
        let fade = (progress * PI).sin().clamp(0.0, 1.0) * event.intensity.clamp(0.1, 1.0);
        match event.kind {
            AmbientEventKind::Streak => {
                let head_x = (0.10 + progress * 0.82) * w;
                let head_y = (0.18 + progress * 0.54) * h;
                let tail_len = (event.size * w).clamp(24.0, 96.0);
                scene.strokes.push(VectorStrokePath {
                    segments: vec![
                        VectorSegment::MoveTo(VectorPoint::new(
                            head_x - tail_len,
                            head_y - tail_len * 0.16,
                        )),
                        VectorSegment::LineTo(VectorPoint::new(head_x, head_y)),
                    ],
                    width_px: 1.6,
                    color: RgbaColor::new(event.color, fade),
                    dash_px: None,
                });
                scene.circles.push(VectorCircle {
                    center: VectorPoint::new(head_x, head_y),
                    radius_px: 2.2,
                    color: RgbaColor::new(event.color, fade),
                });
            }
            AmbientEventKind::Burst => {
                let cx = w * 0.5;
                let cy = h * 0.5;
                let radius = progress * (event.size * w).clamp(16.0, 72.0);
                for spoke in 0..8usize {
                    let angle = (spoke as f32 / 8.0) * TAU;
                    let pt = VectorPoint::new(
                        cx + radius * angle.cos(),
                        cy + radius * 0.35 * angle.sin(),
                    );
                    scene.circles.push(VectorCircle {
                        center: pt,
                        radius_px: 1.8,
                        color: RgbaColor::new(event.color, fade),
                    });
                }
            }
        }
    }

    scene
}

/// Converts a slice of local `VectorSegment`s into a GPUI `PathBuilder` offset by `(ox, oy)`.
fn apply_segments(
    builder: &mut PathBuilder,
    segments: &[VectorSegment],
    ox: f32,
    oy: f32,
) -> bool {
    let mut has_geometry = false;
    for &seg in segments {
        match seg {
            VectorSegment::MoveTo(pt) => {
                builder.move_to(point(px(ox + pt.x), px(oy + pt.y)));
                has_geometry = true;
            }
            VectorSegment::LineTo(pt) => {
                builder.line_to(point(px(ox + pt.x), px(oy + pt.y)));
            }
            VectorSegment::QuadTo { ctrl, to } => {
                builder.curve_to(
                    point(px(ox + to.x), px(oy + to.y)),
                    point(px(ox + ctrl.x), px(oy + ctrl.y)),
                );
            }
            VectorSegment::Close => {
                builder.close();
            }
        }
    }
    has_geometry
}

/// Paints an `AmbientVectorScene` directly onto GPUI's Metal canvas at native display DPI.
pub(crate) fn paint_ambient_vector_scene(
    scene: &AmbientVectorScene,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < MIN_VIEWPORT_EXTENT_PX || h < MIN_VIEWPORT_EXTENT_PX {
        return;
    }

    if scene.backdrop_bands.is_empty() {
        window.paint_quad(fill(bounds, scene.backdrop.to_background()));
    } else {
        for band in &scene.backdrop_bands {
            let y0 = oy + band.y0_frac * h;
            let band_h = ((band.y1_frac - band.y0_frac) * h).max(1.0);
            let band_bounds = Bounds::new(point(px(ox), px(y0)), gpui::size(px(w), px(band_h)));
            window.paint_quad(fill(band_bounds, band.gradient.to_background()));
        }
    }

    for fill_path in &scene.fills {
        let mut builder = PathBuilder::fill();
        if apply_segments(&mut builder, &fill_path.segments, ox, oy)
            && let Ok(path) = builder.build()
        {
            window.paint_path(path, fill_path.gradient.to_background());
        }
    }

    for stroke_path in &scene.strokes {
        let mut builder = PathBuilder::stroke(px(stroke_path.width_px));
        if let Some([dash, gap]) = stroke_path.dash_px {
            builder = builder.dash_array(&[px(dash), px(gap)]);
        }
        if apply_segments(&mut builder, &stroke_path.segments, ox, oy)
            && let Ok(path) = builder.build()
        {
            window.paint_path(path, stroke_path.color.to_hsla());
        }
    }

    for circle in &scene.circles {
        if circle.radius_px <= 0.1 {
            continue;
        }
        let cx = ox + circle.center.x;
        let cy = oy + circle.center.y;
        let mut builder = PathBuilder::fill();
        for step in 0..CIRCLE_SEGMENTS {
            let angle = (step as f32 / CIRCLE_SEGMENTS as f32) * TAU;
            let pt = point(
                px(cx + circle.radius_px * angle.cos()),
                px(cy + circle.radius_px * angle.sin()),
            );
            if step == 0 {
                builder.move_to(pt);
            } else {
                builder.line_to(pt);
            }
        }
        builder.close();
        if let Ok(path) = builder.build() {
            window.paint_path(path, circle.color.to_hsla());
        }
    }
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{AmbientSliverState, CustomAmbientSpec, ThemeColors, ThemePreset};

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn all_6_vector_presets_synthesize_distinct_finite_geometry_at_56px_height() {
        let colors = ThemeColors::from_preset(ThemePreset::OwoBrass);
        let mut scenes = Vec::new();
        for preset in VectorAmbientPreset::ALL {
            let scene =
                synthesize_ambient_vector_scene(preset, None, &colors, "working", 720.0, 56.0, 4200);
            assert!(
                !scene.strokes.is_empty(),
                "expected vector strokes for {preset:?}"
            );
            for stroke in &scene.strokes {
                assert!(stroke.width_px.is_finite() && stroke.width_px > 0.0);
                assert!(!stroke.segments.is_empty());
                for seg in &stroke.segments {
                    match *seg {
                        VectorSegment::MoveTo(p) | VectorSegment::LineTo(p) => {
                            assert!(p.x.is_finite() && p.y.is_finite());
                        }
                        VectorSegment::QuadTo { ctrl, to } => {
                            assert!(
                                ctrl.x.is_finite()
                                    && ctrl.y.is_finite()
                                    && to.x.is_finite()
                                    && to.y.is_finite()
                            );
                        }
                        VectorSegment::Close => {}
                    }
                }
            }
            scenes.push((preset, scene));
        }

        for i in 0..scenes.len() {
            for j in (i + 1)..scenes.len() {
                assert_ne!(
                    scenes[i].1, scenes[j].1,
                    "presets {:?} and {:?} must synthesize distinct vector scenes",
                    scenes[i].0, scenes[j].0
                );
            }
        }
    }

    #[test]
    fn all_6_telemetry_states_and_all_9_themes_harmonize_cleanly_including_light_themes() {
        for theme in ThemePreset::ALL {
            let colors = ThemeColors::from_preset(theme);
            let mut state_scenes = Vec::new();
            for state in AmbientSliverState::AMBIENT_STATES {
                let scene = synthesize_ambient_vector_scene(
                    VectorAmbientPreset::HarmonicRibbons,
                    None,
                    &colors,
                    state,
                    680.0,
                    56.0,
                    4_200,
                );
                assert_eq!(scene.backdrop.start.rgb, colors.bg_window);
                assert!(!scene.fills.is_empty());
                assert!(!scene.strokes.is_empty());
                state_scenes.push((state, scene));
            }
            for i in 0..state_scenes.len() {
                for j in (i + 1)..state_scenes.len() {
                    assert_ne!(
                        state_scenes[i].1, state_scenes[j].1,
                        "states {:?} and {:?} must render distinct vector scenes on {theme:?}",
                        state_scenes[i].0, state_scenes[j].0
                    );
                }
            }
        }

        let brass = ThemeColors::from_preset(ThemePreset::OwoBrass);
        let light = ThemeColors::from_preset(ThemePreset::SlateLight);
        let brass_ctx = VectorStyleContext::resolve(&brass, "working", 4_200);
        let light_ctx = VectorStyleContext::resolve(&light, "working", 4_200);
        assert!(!brass_ctx.is_light_theme);
        assert!(light_ctx.is_light_theme);
    }

    #[test]
    fn custom_ambient_spec_synthesizes_native_vector_scene_without_pixel_buffers() -> TestResult {
        let spec = CustomAmbientSpec::parse_json(
            r##"{"version":1,"id":"sunset_waves","label":"Sunset Waves","speed":1.0,"gradient":[{"pos":0.0,"color":"#12091E"},{"pos":0.5,"color":"#241132"},{"pos":1.0,"color":"#3B1740"}],"layers":[{"kind":"wave","color":"#F97316","amplitude":0.4,"frequency":1.6,"speed":0.8,"opacity":0.55},{"kind":"caustic","color":"#FDE047","amplitude":0.2,"frequency":1.2,"speed":0.6,"opacity":0.4}],"particles":[{"motion":"swim","color":"#FDE047","count":6,"size":0.06,"speed":0.4,"opacity":0.7}],"events":[{"kind":"streak","color":"#FFFFFF","period_ms":3000,"duration_ms":600,"intensity":0.8}]}"##,
        )?;
        let colors = ThemeColors::default();
        let scene = synthesize_ambient_vector_scene(
            VectorAmbientPreset::HarmonicRibbons,
            Some(&spec),
            &colors,
            "idle",
            640.0,
            56.0,
            300,
        );
        assert_eq!(scene.backdrop_bands.len(), 2);
        assert!(!scene.fills.is_empty());
        assert!(!scene.strokes.is_empty());
        assert!(!scene.circles.is_empty());
        Ok(())
    }

    #[test]
    fn zero_or_tiny_bounds_synthesize_safe_empty_geometry() {
        let colors = ThemeColors::default();
        let scene = synthesize_ambient_vector_scene(
            VectorAmbientPreset::WatchmakerOrbitalArcs,
            None,
            &colors,
            "idle",
            0.0,
            0.0,
            1_000,
        );
        assert!(scene.fills.is_empty());
        assert!(scene.strokes.is_empty());
        assert!(scene.circles.is_empty());
    }
}
