use std::sync::Arc;

use gpui::{
    BoxShadow, Context, MouseButton, RenderImage, canvas, div, point, prelude::*, px, rgb, rgba,
};
use owo_mux_core::{
    AMBIENT_FRAME_INTERVAL_MS, AmbientPreset, AmbientSliverState, CoreError, CustomAmbientSpec,
    ThemeColors, VectorAmbientPreset,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::ambient_vector::{paint_ambient_vector_scene, synthesize_ambient_vector_scene};
use crate::panels::simple_tooltip_builder;

/// Maximum elapsed milliseconds folded into `phase_ms` on a single tick so sleep/wake gaps never cause abrupt phase jumps.
const MAX_AMBIENT_STEP_MS: u64 = 250;
/// Subtle hover opacity applied to `#ambient-wasm-sliver` so pointer affordance is visible and GPUI 0.2.2 dismisses tooltips cleanly on mouse-leave.
const AMBIENT_BAR_HOVER_OPACITY: f32 = 0.96;
/// Hover tooltip copy explaining that clicking the ambient bar opens the Ambient configuration Session.
const AMBIENT_BAR_TOOLTIP: &str = "Click to configure ambient style or visibility";
/// Corner radius in logical pixels of the Row 1 Col 2 Live Ambient Bar inset card (`ui-grid-and-chrome.md` Section 2).
pub const AMBIENT_CARD_RADIUS_PX: f32 = 10.0;
/// Tight downward contact drop-shadow tint beneath `#ambient-wasm-sliver` (`#000000` at 35% opacity).
const AMBIENT_SHADOW_PRIMARY_RGBA: u32 = 0x0000_0059;
/// Vertical offset in logical pixels of the primary downward contact shadow beneath `#ambient-wasm-sliver`.
const AMBIENT_SHADOW_PRIMARY_OFFSET_Y_PX: f32 = 4.0;
/// Blur radius in logical pixels of the primary downward contact shadow beneath `#ambient-wasm-sliver`.
const AMBIENT_SHADOW_PRIMARY_BLUR_PX: f32 = 12.0;
/// Wide diffuse downward ambient drop-shadow tint beneath `#ambient-wasm-sliver` (`#000000` at 19% opacity).
const AMBIENT_SHADOW_DIFFUSE_RGBA: u32 = 0x0000_0030;
/// Vertical offset in logical pixels of the diffuse downward ambient shadow beneath `#ambient-wasm-sliver`.
const AMBIENT_SHADOW_DIFFUSE_OFFSET_Y_PX: f32 = 8.0;
/// Blur radius in logical pixels of the diffuse downward ambient shadow beneath `#ambient-wasm-sliver`.
const AMBIENT_SHADOW_DIFFUSE_BLUR_PX: f32 = 20.0;

/// Non-persisted hover-preview override applied to the top Ambient bar without mutating `ambient.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmbientPreviewTarget {
    /// Previewing a built-in procedural ambient preset.
    Builtin(AmbientPreset),
    /// Previewing a declarative custom procedural ambient specification.
    Custom(Arc<CustomAmbientSpec>),
}

/// Native GPUI high-DPI vector ambient host, 24 FPS deadline scheduler, and preview state for the 56 px Row 1 Col 2 bar.
///
/// Renders all 6 canonical vector presets and declarative custom ambients directly via `gpui::canvas`
/// and `PathBuilder` (`window.paint_path` / `window.paint_quad`) on Metal at full Retina DPI with zero
/// stretched `160x18` pixel buffers, zero `CoreVideo`/`IOSurface` FFI, zero `RenderImage` atlas churn,
/// and strictly 0 Hz idle CPU whenever hidden, paused, occluded, or unfocused.
pub struct AmbientSliverHost {
    /// Pure-Rust visibility and preset selection persisted to `ambient.json`.
    state: AmbientSliverState,
    /// Active theme palette harmonizing the 6-state Vector Ambient Top Bar surface.
    theme_colors: ThemeColors,
    /// Active telemetry ambient state (`idle`, `thinking`, `working`, `happy`, `alert`, `sleeping`).
    ambient_state: &'static str,
    /// Optional active declarative custom ambient specification overriding `state.preset()`.
    custom_spec: Option<Arc<CustomAmbientSpec>>,
    /// Optional transient hover-preview target rendered live without mutating `state` or `ambient.json`.
    preview_target: Option<AmbientPreviewTarget>,
    /// Mirrors whether the parent GPUI window is active so animation freezes at 0 Hz on blur.
    window_is_active: bool,
    /// Explicit pause flag freezing frame advancement while keeping the last vector frame visible.
    paused: bool,
    /// Tracks whether a full-window modal overlay is occluding the ambient bar non-destructively.
    occluded: bool,
    /// Accumulated animation phase clock in milliseconds, advancing only while `should_animate_now()`.
    phase_ms: u64,
    /// Monotonic shell timestamp when the latest frame was presented, or `None` when freshly primed/resumed.
    last_frame_at_ms: Option<u64>,
    /// Tracks whether the vector bar has been primed for display while visible.
    frame_ready: bool,
}

impl AmbientSliverHost {
    /// Creates an idle native vector ambient bar host with zero GPU textures or pixel buffers allocated.
    pub fn new(initial_state: AmbientSliverState, window_is_active: bool) -> Self {
        Self {
            state: initial_state,
            theme_colors: ThemeColors::default(),
            ambient_state: "idle",
            custom_spec: None,
            preview_target: None,
            window_is_active,
            paused: false,
            occluded: false,
            phase_ms: 0,
            last_frame_at_ms: None,
            frame_ready: false,
        }
    }

    /// Returns the active `ThemeColors` currently harmonizing the ambient bar.
    #[allow(dead_code)]
    pub const fn theme_colors(&self) -> ThemeColors {
        self.theme_colors
    }

    /// Returns the active 6-state ambient telemetry slug (`idle`, `thinking`, `working`, `happy`, `alert`, `sleeping`).
    pub const fn ambient_state(&self) -> &'static str {
        self.ambient_state
    }

    /// Updates the active theme palette and marks the vector bar ready when visible.
    pub fn set_theme(&mut self, colors: ThemeColors) -> bool {
        if self.theme_colors == colors {
            return false;
        }
        self.theme_colors = colors;
        if self.state.is_visible() {
            self.frame_ready = true;
        }
        true
    }

    /// Updates the active 6-state ambient telemetry slug and marks the vector bar ready when visible.
    #[allow(dead_code)]
    pub fn set_ambient_state(&mut self, state: &'static str) -> bool {
        if self.ambient_state == state {
            return false;
        }
        self.ambient_state = state;
        if self.state.is_visible() {
            self.frame_ready = true;
        }
        true
    }

    /// Returns a cloned snapshot of the current visibility and preset state.
    pub fn state(&self) -> AmbientSliverState {
        self.state.clone()
    }

    /// Returns the active custom ambient slug if a declarative custom ambient is currently rendered.
    pub fn custom_ambient_id(&self) -> Option<&str> {
        self.custom_spec.as_deref().map(|spec| spec.id.as_str())
    }

    /// Returns whether the top-middle ambient bar is toggled visible.
    pub const fn is_visible(&self) -> bool {
        self.state.is_visible()
    }

    /// Returns whether a full-window modal overlay is currently occluding the ambient bar.
    pub const fn is_occluded(&self) -> bool {
        self.occluded
    }

    /// Returns whether ambient animation playback is explicitly paused.
    #[allow(dead_code)]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns the currently selected persisted ambient preset.
    pub const fn preset(&self) -> AmbientPreset {
        self.state.preset()
    }

    /// Returns the canonical high-DPI `VectorAmbientPreset` currently effective for rendering.
    pub fn effective_vector_preset(&self) -> VectorAmbientPreset {
        self.effective_preset().vector_preset()
    }

    /// Returns `true` when a transient hover-preview override is currently active.
    pub const fn is_previewing(&self) -> bool {
        self.preview_target.is_some()
    }

    /// Returns the effective built-in ambient preset currently rendered (preview override or persisted preset).
    pub fn effective_preset(&self) -> AmbientPreset {
        match self.preview_target.as_ref() {
            Some(AmbientPreviewTarget::Builtin(preset)) => *preset,
            Some(AmbientPreviewTarget::Custom(_)) | None => self.state.preset(),
        }
    }

    /// Returns the effective custom ambient spec currently rendered, returning `None` while previewing a built-in preset.
    pub fn effective_custom_spec(&self) -> Option<&CustomAmbientSpec> {
        match self.preview_target.as_ref() {
            Some(AmbientPreviewTarget::Builtin(_)) => None,
            Some(AmbientPreviewTarget::Custom(spec)) => Some(spec.as_ref()),
            None => self.custom_spec.as_deref(),
        }
    }

    /// Returns a cheap `Arc` clone of the effective custom ambient spec for zero-copy canvas painting.
    fn effective_custom_spec_arc(&self) -> Option<Arc<CustomAmbientSpec>> {
        match self.preview_target.as_ref() {
            Some(AmbientPreviewTarget::Builtin(_)) => None,
            Some(AmbientPreviewTarget::Custom(spec)) => Some(Arc::clone(spec)),
            None => self.custom_spec.clone(),
        }
    }

    /// Returns `true` when the currently effective rendered output already matches `(preset, custom_spec)`.
    fn effective_matches(
        &self,
        preset: AmbientPreset,
        custom_spec: Option<&CustomAmbientSpec>,
    ) -> bool {
        match (self.effective_custom_spec(), custom_spec) {
            (Some(current), Some(target)) => current == target,
            (None, None) => self.effective_preset() == preset,
            _ => false,
        }
    }

    /// Applies a transient built-in preset hover preview without mutating persisted state.
    ///
    /// Returns `true` when the effective rendered style changed and callers should repaint `AmbientPanelView`.
    pub fn set_preview_preset(&mut self, preset: AmbientPreset) -> bool {
        let visual_changed = !self.effective_matches(preset, None);
        self.preview_target = Some(AmbientPreviewTarget::Builtin(preset));
        if visual_changed && self.state.is_visible() {
            self.frame_ready = true;
        }
        visual_changed
    }

    /// Applies a transient custom ambient hover preview without mutating persisted state.
    ///
    /// Returns `true` when the effective rendered style changed and callers should repaint `AmbientPanelView`.
    pub fn set_preview_custom_ambient(&mut self, spec: Arc<CustomAmbientSpec>) -> bool {
        let visual_changed = !self.effective_matches(self.state.preset(), Some(spec.as_ref()));
        self.preview_target = Some(AmbientPreviewTarget::Custom(spec));
        if visual_changed && self.state.is_visible() {
            self.frame_ready = true;
        }
        visual_changed
    }

    /// Clears the active hover preview only if it still targets custom ambient `ambient_id`, guarding against hover-leave races.
    pub fn clear_preview_if_custom(&mut self, ambient_id: &str) -> bool {
        if matches!(
            self.preview_target.as_ref(),
            Some(AmbientPreviewTarget::Custom(spec)) if spec.id == ambient_id
        ) {
            self.clear_preview()
        } else {
            false
        }
    }

    /// Clears any active hover preview and restores the committed ambient style without touching persisted state.
    ///
    /// Returns `true` when the effective rendered style changed and callers should repaint `AmbientPanelView`.
    pub fn clear_preview(&mut self) -> bool {
        if self.preview_target.is_none() {
            return false;
        }
        let committed_preset = self.state.preset();
        let committed_custom = self.custom_spec.clone();
        let visual_changed = !self.effective_matches(committed_preset, committed_custom.as_deref());
        self.preview_target = None;
        if visual_changed && self.state.is_visible() {
            self.frame_ready = true;
        }
        visual_changed
    }

    /// Returns `true` strictly when visible, unpaused, unoccluded, and the window is active.
    pub const fn should_animate_now(&self) -> bool {
        self.state.should_animate(self.window_is_active) && !self.occluded && !self.paused
    }

    /// Returns `true` when the ambient vector bar has been primed for display while visible.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn has_ready_frame(&self) -> bool {
        self.frame_ready
    }

    /// Explicitly shows or hides the ambient bar.
    ///
    /// Hiding immediately clears any hover preview and resets readiness so zero animation wakeups remain while off.
    pub fn set_visible(&mut self, visible: bool) -> Result<(), CoreError> {
        self.state.set_visible(visible);
        if visible {
            self.last_frame_at_ms = None;
        } else {
            self.close_runtime();
        }
        Ok(())
    }

    /// Switches to a built-in preset and clears any custom or hover-preview override.
    pub fn set_preset(&mut self, preset: AmbientPreset) {
        self.preview_target = None;
        self.custom_spec = None;
        self.state.set_preset(preset);
        if self.state.is_visible() {
            self.frame_ready = true;
        }
    }

    /// Activates a declarative custom procedural ambient spec and clears any hover preview.
    pub fn set_custom_ambient(&mut self, spec: Arc<CustomAmbientSpec>) {
        self.preview_target = None;
        self.state.set_custom_ambient_id(Some(spec.id.clone()));
        self.custom_spec = Some(spec);
        if self.state.is_visible() {
            self.frame_ready = true;
        }
    }

    /// Clears any active custom ambient override and reverts to the persisted built-in preset.
    pub fn clear_custom_ambient(&mut self) {
        if self.custom_spec.is_none() && self.state.custom_ambient_id().is_none() {
            return;
        }
        self.custom_spec = None;
        self.state.set_custom_ambient_id(None);
        if self.state.is_visible() {
            self.frame_ready = true;
        }
    }

    /// Pauses or resumes the ambient animation clock when the GPUI window loses or regains focus.
    pub fn set_window_active(&mut self, active: bool) {
        if self.window_is_active == active {
            return;
        }
        self.window_is_active = active;
        if !active {
            let _ = self.clear_preview();
        }
        self.last_frame_at_ms = None;
    }

    /// Pauses or resumes ambient animation playback without hiding the bar.
    #[allow(dead_code)]
    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.last_frame_at_ms = None;
    }

    /// Locks the ambient bar at a deterministic `phase_ms`, pauses playback, and primes a stable initial vector frame if visible (`PROG-045`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn set_fixed_phase_ms(&mut self, phase_ms: u64) {
        self.phase_ms = phase_ms;
        self.paused = true;
        self.last_frame_at_ms = None;
        if self.state.is_visible() {
            self.frame_ready = true;
        }
    }

    /// Returns the accumulated ambient animation phase clock in milliseconds.
    pub const fn phase_ms(&self) -> u64 {
        self.phase_ms
    }

    /// Non-destructively pauses or resumes ambient animation while a full-window modal overlay is open.
    ///
    /// Preserves `state.visible`, `preset`, and `phase_ms` while clearing any active hover preview.
    pub fn set_occluded(&mut self, occluded: bool) {
        if self.occluded == occluded {
            return;
        }
        self.occluded = occluded;
        if occluded {
            let _ = self.clear_preview();
        }
        self.last_frame_at_ms = None;
    }

    /// Clears transient playback readiness and preview overrides while retaining persisted settings.
    pub fn close_runtime(&mut self) {
        self.frame_ready = false;
        self.last_frame_at_ms = None;
        self.preview_target = None;
    }

    /// Computes the next monotonic millisecond deadline for a 24 FPS frame update, or `None` for 0 Hz idle CPU.
    pub fn next_frame_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        if !self.should_animate_now() {
            return None;
        }
        if !self.frame_ready {
            return Some(now_ms);
        }
        let interval_ms = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        match self.last_frame_at_ms {
            Some(last_ms) => Some(last_ms.saturating_add(interval_ms)),
            None => Some(now_ms.saturating_add(interval_ms)),
        }
    }

    /// Primes the vector ambient bar for painting and anchors `last_frame_at_ms` when animating.
    pub fn prepare_frame_for_render(&mut self, now_ms: u64) {
        if !self.state.is_visible() {
            return;
        }
        if !self.frame_ready {
            self.frame_ready = true;
            if self.should_animate_now() {
                self.last_frame_at_ms = Some(now_ms);
            }
        } else if self.should_animate_now() && self.last_frame_at_ms.is_none() {
            self.last_frame_at_ms = Some(now_ms);
        }
    }

    /// Advances `phase_ms` when the 24 FPS interval has elapsed, returning `true` when the vector scene needs a repaint.
    pub fn advance_frame_if_due(&mut self, now_ms: u64) -> bool {
        if !self.state.is_visible() {
            return false;
        }
        if !self.frame_ready {
            self.frame_ready = true;
            if self.should_animate_now() {
                self.last_frame_at_ms = Some(now_ms);
            }
            return true;
        }
        if !self.should_animate_now() {
            return false;
        }
        let interval_ms = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        let Some(last_ms) = self.last_frame_at_ms else {
            self.last_frame_at_ms = Some(now_ms);
            return false;
        };
        if now_ms < last_ms.saturating_add(interval_ms) {
            return false;
        }
        let delta_ms = now_ms.saturating_sub(last_ms).min(MAX_AMBIENT_STEP_MS);
        self.phase_ms = self.phase_ms.wrapping_add(delta_ms);
        self.last_frame_at_ms = Some(now_ms);
        true
    }

    /// Returns an empty list because pure GPUI vector painting allocates zero `RenderImage` textures.
    pub fn drain_droppable_frames(&mut self) -> Vec<Arc<RenderImage>> {
        Vec::new()
    }
}

/// Builds the downward GPUI `BoxShadow` layers grounding `#ambient-wasm-sliver` over `#center-terminal-panel`.
fn ambient_bar_drop_shadows() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: rgba(AMBIENT_SHADOW_PRIMARY_RGBA).into(),
            offset: point(px(0.0), px(AMBIENT_SHADOW_PRIMARY_OFFSET_Y_PX)),
            blur_radius: px(AMBIENT_SHADOW_PRIMARY_BLUR_PX),
            spread_radius: px(0.0),
        },
        BoxShadow {
            color: rgba(AMBIENT_SHADOW_DIFFUSE_RGBA).into(),
            offset: point(px(0.0), px(AMBIENT_SHADOW_DIFFUSE_OFFSET_Y_PX)),
            blur_radius: px(AMBIENT_SHADOW_DIFFUSE_BLUR_PX),
            spread_radius: px(0.0),
        },
    ]
}

/// Renders the full-bleed `56 px` Row 1 Col 2 Live Ambient Bar as native high-DPI GPUI vector art
/// inside its `10 px`-radius card with zero text/title/badge overlay and zero bottom underline.
pub(crate) fn render_ambient_sliver(
    host: &AmbientSliverHost,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let vector_preset = host.effective_vector_preset();
    let custom_spec = host.effective_custom_spec_arc();
    let ambient_state = host.ambient_state();
    let phase_ms = host.phase_ms();

    let vector_canvas = canvas(
        |_bounds, _window, _cx| {},
        move |bounds, (), window, _cx| {
            let width_px = f32::from(bounds.size.width);
            let height_px = f32::from(bounds.size.height);
            let scene = synthesize_ambient_vector_scene(
                vector_preset,
                custom_spec.as_deref(),
                &colors,
                ambient_state,
                width_px,
                height_px,
                phase_ms,
            );
            paint_ambient_vector_scene(&scene, bounds, window);
        },
    )
    .size_full();

    let canvas_slot = div()
        .id("ambient-wasm-canvas-slot")
        .size_full()
        .overflow_hidden()
        .child(vector_canvas);

    let bar = div()
        .id("ambient-wasm-sliver")
        .relative()
        .w_full()
        .h(px(crate::theme::AMBIENT_SLIVER_HEIGHT_PX))
        .rounded(px(AMBIENT_CARD_RADIUS_PX))
        .overflow_hidden()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .shadow(ambient_bar_drop_shadows())
        .cursor_pointer()
        .hover(|style| style.opacity(AMBIENT_BAR_HOVER_OPACITY))
        .tooltip(simple_tooltip_builder(AMBIENT_BAR_TOOLTIP, colors))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.toggle_ambient_picker(window, cx);
            }),
        )
        .child(canvas_slot);

    div()
        .id("ambient-sliver-layer")
        .relative()
        .size_full()
        .child(bar)
}

#[cfg(test)]
mod tests {
    use owo_mux_core::ThemePreset;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn host_schedules_24fps_strictly_while_active_and_drops_to_zero_hz_when_idle() -> TestResult {
        let interval = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        assert!(AmbientSliverState::default().is_visible());
        let mut host = AmbientSliverHost::new(
            AmbientSliverState::new(false, AmbientPreset::default()),
            true,
        );

        assert!(!host.is_visible());
        assert!(!host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(1_000), None);
        assert!(!host.has_ready_frame());

        host.set_visible(true)?;
        assert!(host.is_visible());
        assert!(host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(1_000), Some(1_000));

        assert!(host.advance_frame_if_due(1_000));
        assert!(host.has_ready_frame());
        assert_eq!(host.phase_ms, 0);
        assert_eq!(host.next_frame_deadline_ms(1_000), Some(1_000 + interval));

        assert!(!host.advance_frame_if_due(1_000 + interval - 1));
        assert_eq!(host.phase_ms, 0);

        assert!(host.advance_frame_if_due(1_000 + interval));
        assert_eq!(host.phase_ms, interval);
        assert_eq!(
            host.next_frame_deadline_ms(1_000 + interval),
            Some(1_000 + interval * 2)
        );

        assert!(host.advance_frame_if_due(1_000 + interval + 5_000));
        assert_eq!(host.phase_ms, interval + MAX_AMBIENT_STEP_MS);

        host.set_window_active(false);
        assert!(!host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(10_000), None);
        assert!(!host.advance_frame_if_due(10_500));

        host.set_window_active(true);
        assert!(host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(10_500), Some(10_500 + interval));

        host.set_paused(true);
        assert!(host.is_paused());
        assert!(!host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(10_600), None);
        assert!(!host.advance_frame_if_due(10_700));
        host.set_paused(false);
        assert!(!host.is_paused());
        assert!(host.should_animate_now());

        host.set_occluded(true);
        assert!(host.is_occluded());
        assert!(host.is_visible());
        assert!(!host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(10_800), None);
        assert!(!host.advance_frame_if_due(10_900));

        host.set_occluded(false);
        assert!(!host.is_occluded());
        assert!(host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(10_900), Some(10_900 + interval));

        host.set_visible(false)?;
        assert!(!host.is_visible());
        assert!(!host.has_ready_frame());
        assert_eq!(host.next_frame_deadline_ms(11_000), None);
        assert!(host.drain_droppable_frames().is_empty());
        Ok(())
    }

    #[test]
    fn preset_cycling_maps_all_presets_onto_all_6_canonical_vector_styles() -> TestResult {
        let mut host = AmbientSliverHost::new(AmbientSliverState::default(), true);
        host.set_visible(true)?;

        let expected_first_six = [
            (
                AmbientPreset::HarmonicRibbons,
                VectorAmbientPreset::HarmonicRibbons,
            ),
            (
                AmbientPreset::TopographicIsolines,
                VectorAmbientPreset::TopographicIsolines,
            ),
            (
                AmbientPreset::ConstellationTelemetry,
                VectorAmbientPreset::ConstellationTelemetry,
            ),
            (
                AmbientPreset::PrecisionOscilloscope,
                VectorAmbientPreset::PrecisionOscilloscope,
            ),
            (
                AmbientPreset::ArchitecturalHorizon,
                VectorAmbientPreset::ArchitecturalHorizon,
            ),
            (
                AmbientPreset::WatchmakerOrbitalArcs,
                VectorAmbientPreset::WatchmakerOrbitalArcs,
            ),
        ];

        for (preset, expected_vector) in expected_first_six {
            host.set_preset(preset);
            assert_eq!(host.preset(), preset);
            assert_eq!(host.effective_vector_preset(), expected_vector);
        }

        host.set_preset(AmbientPreset::HarmonicRibbons);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::WatchmakerOrbitalArcs);
        Ok(())
    }

    #[test]
    fn hover_preview_lifecycle_preserves_persisted_state_guards_leave_race_and_clears_on_commit_or_dismiss()
    -> TestResult {
        let custom_spec = Arc::new(CustomAmbientSpec::parse_json(
            r##"{"version":1,"id":"sunset_waves","label":"Sunset Waves","speed":1.0,"gradient":[{"pos":0.0,"color":"#12091E"},{"pos":1.0,"color":"#3B1740"}],"layers":[{"kind":"wave","color":"#F97316","amplitude":0.4,"frequency":1.6,"speed":0.8,"opacity":0.55}],"particles":[],"events":[]}"##,
        )?);
        let committed_state = AmbientSliverState::new(true, AmbientPreset::HarmonicRibbons);
        let mut host = AmbientSliverHost::new(committed_state.clone(), true);

        assert!(!host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::HarmonicRibbons);
        assert!(host.effective_custom_spec().is_none());

        assert!(host.set_preview_preset(AmbientPreset::WatchmakerOrbitalArcs));
        assert!(host.is_previewing());
        assert_eq!(
            host.effective_preset(),
            AmbientPreset::WatchmakerOrbitalArcs
        );
        assert_eq!(
            host.effective_vector_preset(),
            VectorAmbientPreset::WatchmakerOrbitalArcs
        );
        assert_eq!(host.preset(), AmbientPreset::HarmonicRibbons);
        assert_eq!(host.state(), committed_state);

        assert!(host.clear_preview());
        assert!(!host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::HarmonicRibbons);

        assert!(host.set_preview_custom_ambient(Arc::clone(&custom_spec)));
        assert!(host.is_previewing());
        assert_eq!(host.effective_custom_spec(), Some(custom_spec.as_ref()));
        assert_eq!(host.custom_ambient_id(), None);
        assert!(!host.clear_preview_if_custom("other_custom"));
        assert!(host.clear_preview_if_custom("sunset_waves"));
        assert!(!host.is_previewing());

        host.set_custom_ambient(Arc::clone(&custom_spec));
        assert_eq!(host.custom_ambient_id(), Some("sunset_waves"));
        assert!(host.set_preview_preset(AmbientPreset::PrecisionOscilloscope));
        assert!(host.effective_custom_spec().is_none());
        assert_eq!(
            host.effective_preset(),
            AmbientPreset::PrecisionOscilloscope
        );

        host.set_preset(AmbientPreset::PrecisionOscilloscope);
        assert!(!host.is_previewing());
        assert_eq!(host.custom_ambient_id(), None);

        assert!(host.set_preview_preset(AmbientPreset::ArchitecturalHorizon));
        host.set_occluded(true);
        assert!(!host.is_previewing());
        host.set_occluded(false);

        assert!(host.set_preview_preset(AmbientPreset::WatchmakerOrbitalArcs));
        host.set_window_active(false);
        assert!(!host.is_previewing());
        Ok(())
    }

    #[test]
    fn locks_56px_card_contract_and_updates_theme_and_telemetry_state() -> TestResult {
        assert_eq!(crate::theme::AMBIENT_SLIVER_HEIGHT_PX, 56.0);
        assert_eq!(AMBIENT_CARD_RADIUS_PX, 10.0);

        let slate_light = ThemeColors::from_preset(ThemePreset::SlateLight);
        let mut host = AmbientSliverHost::new(
            AmbientSliverState::new(true, AmbientPreset::HarmonicRibbons),
            true,
        );
        host.prepare_frame_for_render(100);
        assert!(host.has_ready_frame());
        assert!(host.set_theme(slate_light));
        assert!(!host.set_theme(slate_light));
        assert!(host.set_ambient_state("alert"));
        assert!(!host.set_ambient_state("alert"));
        assert_eq!(host.ambient_state(), "alert");
        assert_eq!(host.theme_colors(), slate_light);
        Ok(())
    }
}
