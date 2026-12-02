use std::sync::Arc;

use code_buddy_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_INTERVAL_MS, AMBIENT_FRAME_WIDTH, AmbientPreset,
    AmbientSliverState, CoreError, ThemeColors, render_ambient_frame,
};
use gpui::{
    BoxShadow, Context, FontWeight, ImageSource, MouseButton, ObjectFit, RenderImage, div, img,
    point, prelude::*, px, rgb, rgba,
};
use image::{Frame, RgbaImage};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;
use crate::theme;

/// Byte length of one `AMBIENT_FRAME_WIDTH x AMBIENT_FRAME_HEIGHT` RGBA/BGRA8 ambient frame (`160 * 18 * 4 = 11,520` bytes).
const AMBIENT_FRAME_BYTES: usize = AMBIENT_FRAME_WIDTH * AMBIENT_FRAME_HEIGHT * 4;
/// Maximum elapsed milliseconds folded into `phase_ms` on a single tick so sleep/wake gaps never cause abrupt shader jumps.
const MAX_AMBIENT_STEP_MS: u64 = 250;
/// Subtle hover opacity applied to `#ambient-wasm-sliver` so pointer affordance is visible and GPUI 0.2.2 dismisses tooltips cleanly on mouse-leave.
const AMBIENT_BAR_HOVER_OPACITY: f32 = 0.96;
/// Hover tooltip copy explaining that clicking the ambient bar opens the style picker and hide popover.
const AMBIENT_BAR_TOOLTIP: &str = "Click to change ambient style or hide";
/// Compact logical width in pixels of the floating ambient style/hide popover (224 px fits "Breathing Moiré", active check, and "Hide Ambient Bar ⌘⇧V").
const AMBIENT_POPOVER_WIDTH_PX: f32 = 224.0;
/// Vertical gap in logical pixels separating the floating style popover from the 56 px ambient bar bottom hairline.
const AMBIENT_POPOVER_TOP_GAP_PX: f32 = 6.0;
/// Height in logical pixels of each stepped translucent fade band beneath the ambient bar (4 × 3 px = 12 px soft terminal edge feather).
const AMBIENT_FEATHER_STRIP_HEIGHT_PX: f32 = 3.0;
/// Descending alpha ramp (`0..=255`) for the 4-band soft translucent edge feather cast below the 56 px ambient bar over `#center-terminal-panel`.
const AMBIENT_FEATHER_BAND_ALPHAS: [u8; 4] = [0x52, 0x34, 0x1A, 0x0A];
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

/// Compact state passed into the Left Sidebar footer to render the ambient sliver toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AmbientFooterProps {
    /// Whether the top-middle ambient visualization bar is currently visible.
    pub(crate) visible: bool,
    /// Currently selected slow ambient preset.
    pub(crate) preset: AmbientPreset,
}

/// Native GPUI frame cache, 24 FPS deadline scheduler, and popover state for the top-middle ambient bar.
///
/// Renders directly in pure Rust via `code_buddy_core::render_ambient_frame` into BGRA8 `gpui::RenderImage`
/// textures with zero `WKWebView` processes, zero loopback HTTP servers, and strictly 0 Hz idle CPU
/// whenever hidden, paused, occluded, or unfocused.
pub struct AmbientSliverHost {
    /// Pure-Rust visibility and preset selection persisted to `ambient.json`.
    state: AmbientSliverState,
    /// Mirrors whether the parent GPUI window is active so animation freezes at 0 Hz on blur.
    window_is_active: bool,
    /// Explicit pause flag freezing frame advancement while keeping the last frame visible.
    paused: bool,
    /// Tracks whether a full-window modal overlay is occluding the ambient bar non-destructively.
    occluded: bool,
    /// Whether the click-to-pick style and hide popover is currently open beneath the ambient bar.
    picker_open: bool,
    /// Accumulated animation phase clock in milliseconds, advancing only while `should_animate_now()`.
    phase_ms: u64,
    /// Monotonic shell timestamp when the latest frame was rendered, or `None` when freshly primed/resumed.
    last_frame_at_ms: Option<u64>,
    /// Cached BGRA8 GPUI `RenderImage` painted into `#ambient-wasm-sliver`.
    cached_frame: Option<Arc<RenderImage>>,
    /// Preset that produced `cached_frame`, detecting immediate re-render needs on preset change.
    cached_preset: Option<AmbientPreset>,
    /// Superseded `RenderImage`s held until GPUI releases its previous scene-graph clone for safe `cx.drop_image`.
    retired_frames: Vec<Arc<RenderImage>>,
}

impl AmbientSliverHost {
    /// Creates an idle native ambient bar host with zero GPU textures allocated until rendered visible.
    pub fn new(initial_state: AmbientSliverState, window_is_active: bool) -> Self {
        Self {
            state: initial_state,
            window_is_active,
            paused: false,
            occluded: false,
            picker_open: false,
            phase_ms: 0,
            last_frame_at_ms: None,
            cached_frame: None,
            cached_preset: None,
            retired_frames: Vec::new(),
        }
    }

    /// Returns the current visibility and preset state snapshot.
    pub const fn state(&self) -> AmbientSliverState {
        self.state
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

    /// Returns whether the click-to-pick ambient style and hide popover is currently open.
    pub const fn is_picker_open(&self) -> bool {
        self.state.is_visible() && !self.occluded && self.picker_open
    }

    /// Returns the currently selected ambient preset.
    pub const fn preset(&self) -> AmbientPreset {
        self.state.preset()
    }

    /// Returns `true` strictly when visible, unpaused, unoccluded, and the window is active.
    pub const fn should_animate_now(&self) -> bool {
        self.state.should_animate(self.window_is_active) && !self.occluded && !self.paused
    }

    /// Returns the currently cached BGRA8 `RenderImage` frame, if one has been rendered while visible.
    pub fn current_frame(&self) -> Option<Arc<RenderImage>> {
        self.cached_frame.clone()
    }

    /// Toggles bar visibility, retiring GPU frame textures and closing the picker when hidden.
    pub fn toggle_visible(&mut self) -> Result<bool, CoreError> {
        let next_visible = !self.state.is_visible();
        self.set_visible(next_visible)?;
        Ok(next_visible)
    }

    /// Explicitly shows or hides the ambient bar.
    ///
    /// Hiding immediately closes the style popover and retires the cached `RenderImage` so zero
    /// animation wakeups or Metal texture memory remain while the bar is off.
    pub fn set_visible(&mut self, visible: bool) -> Result<(), CoreError> {
        self.state.set_visible(visible);
        if visible {
            self.last_frame_at_ms = None;
        } else {
            self.picker_open = false;
            self.close_runtime();
        }
        Ok(())
    }

    /// Switches the active preset and immediately refreshes the cached frame while visible.
    pub fn set_preset(&mut self, preset: AmbientPreset) {
        self.state.set_preset(preset);
        if self.state.is_visible() && self.cached_preset != Some(preset) {
            self.render_and_store_frame();
        }
    }

    /// Cycles forward to the next ambient preset and returns it.
    pub fn next_preset(&mut self) -> AmbientPreset {
        let next = self.state.next_preset();
        self.set_preset(next);
        next
    }

    /// Cycles backward to the previous ambient preset and returns it.
    #[allow(dead_code)]
    pub fn prev_preset(&mut self) -> AmbientPreset {
        let prev = self.state.prev_preset();
        self.set_preset(prev);
        prev
    }

    /// Pauses or resumes the ambient animation clock when the GPUI window loses or regains focus.
    pub fn set_window_active(&mut self, active: bool) {
        if self.window_is_active == active {
            return;
        }
        self.window_is_active = active;
        if !active {
            self.picker_open = false;
        }
        self.last_frame_at_ms = None;
    }

    /// Pauses or resumes ambient animation playback without hiding the bar or dropping its frame.
    #[allow(dead_code)]
    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.last_frame_at_ms = None;
    }

    /// Non-destructively pauses or resumes ambient animation while a full-window modal overlay is open.
    ///
    /// Preserves `state.visible`, `preset`, and `phase_ms` while dismissing any open style popover.
    pub fn set_occluded(&mut self, occluded: bool) {
        if self.occluded == occluded {
            return;
        }
        self.occluded = occluded;
        if occluded {
            self.picker_open = false;
        }
        self.last_frame_at_ms = None;
    }

    /// Opens or closes the floating style/hide popover, refusing to open while hidden or occluded.
    ///
    /// Returns `true` when the effective open state changed.
    pub fn set_picker_open(&mut self, open: bool) -> bool {
        let next_open = open && self.state.is_visible() && !self.occluded;
        if self.picker_open == next_open {
            return false;
        }
        self.picker_open = next_open;
        true
    }

    /// Toggles the floating style/hide popover beneath the ambient bar and returns whether it is now open.
    pub fn toggle_picker(&mut self) -> bool {
        let desired = !self.is_picker_open();
        self.set_picker_open(desired);
        self.is_picker_open()
    }

    /// Retires the cached `RenderImage` and clears transient playback/popover state while retaining persisted settings.
    pub fn close_runtime(&mut self) {
        if let Some(previous) = self.cached_frame.take() {
            self.retired_frames.push(previous);
        }
        self.cached_preset = None;
        self.last_frame_at_ms = None;
        self.picker_open = false;
    }

    /// Computes the next monotonic millisecond deadline for a 24 FPS frame update, or `None` for 0 Hz idle CPU.
    pub fn next_frame_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        if !self.should_animate_now() {
            return None;
        }
        if self.cached_frame.is_none() || self.cached_preset != Some(self.state.preset()) {
            return Some(now_ms);
        }
        let interval_ms = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        match self.last_frame_at_ms {
            Some(last_ms) => Some(last_ms.saturating_add(interval_ms)),
            None => Some(now_ms.saturating_add(interval_ms)),
        }
    }

    /// Ensures a `RenderImage` frame is ready for painting when visible without advancing `phase_ms` while paused.
    pub fn ensure_frame_ready(&mut self, now_ms: u64) {
        if !self.state.is_visible() {
            return;
        }
        if self.cached_frame.is_none() || self.cached_preset != Some(self.state.preset()) {
            self.render_and_store_frame();
            if self.should_animate_now() {
                self.last_frame_at_ms = Some(now_ms);
            }
        } else if self.should_animate_now() && self.last_frame_at_ms.is_none() {
            self.last_frame_at_ms = Some(now_ms);
        }
    }

    /// Advances `phase_ms` and renders a fresh BGRA8 frame when the 24 FPS interval has elapsed, returning `true` if the frame changed.
    pub fn advance_frame_if_due(&mut self, now_ms: u64) -> bool {
        if !self.state.is_visible() {
            return false;
        }
        if self.cached_frame.is_none() || self.cached_preset != Some(self.state.preset()) {
            self.render_and_store_frame();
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
        self.render_and_store_frame();
        true
    }

    /// Drains retired `RenderImage`s with no remaining GPUI scene-graph holders (`Arc::strong_count == 1`) for safe `cx.drop_image`.
    pub fn drain_droppable_frames(&mut self) -> Vec<Arc<RenderImage>> {
        let mut droppable = Vec::new();
        let mut retained = Vec::new();
        for image in self.retired_frames.drain(..) {
            if Arc::strong_count(&image) == 1 {
                droppable.push(image);
            } else {
                retained.push(image);
            }
        }
        self.retired_frames = retained;
        droppable
    }

    /// Renders the current `(preset, phase_ms)` into a BGRA8 `RenderImage` and retires the previous texture if present.
    fn render_and_store_frame(&mut self) {
        let preset = self.state.preset();
        let Some(next_frame) = build_ambient_frame_image(preset, self.phase_ms) else {
            return;
        };
        if let Some(previous) = self.cached_frame.replace(next_frame) {
            self.retired_frames.push(previous);
        }
        self.cached_preset = Some(preset);
    }
}

/// Renders one `AMBIENT_FRAME_WIDTH x AMBIENT_FRAME_HEIGHT` ambient frame directly into BGRA8 bytes for GPUI Metal upload.
fn render_ambient_bgra_bytes(preset: AmbientPreset, phase_ms: u64) -> Option<Vec<u8>> {
    let mut buffer = vec![0u8; AMBIENT_FRAME_BYTES];
    let written = render_ambient_frame(
        preset,
        AMBIENT_FRAME_WIDTH,
        AMBIENT_FRAME_HEIGHT,
        phase_ms,
        &mut buffer,
    )?;
    if written != AMBIENT_FRAME_BYTES {
        return None;
    }
    for pixel in buffer.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(buffer)
}

/// Wraps a rendered BGRA8 ambient frame into a single-frame GPUI `RenderImage`.
fn build_ambient_frame_image(preset: AmbientPreset, phase_ms: u64) -> Option<Arc<RenderImage>> {
    let bgra = render_ambient_bgra_bytes(preset, phase_ms)?;
    let width = u32::try_from(AMBIENT_FRAME_WIDTH).ok()?;
    let height = u32::try_from(AMBIENT_FRAME_HEIGHT).ok()?;
    let image = RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

/// Combines a 24-bit `0xRRGGBB` color with an 8-bit `alpha` into GPUI's `0xRRGGBBAA` `rgba(...)` format.
const fn rgba_with_alpha(rgb_hex: u32, alpha: u8) -> u32 {
    ((rgb_hex & 0x00FF_FFFF) << 8) | (alpha as u32)
}

/// Returns the stable GPUI element identifier for a preset option row inside `#ambient-style-popover`.
const fn ambient_preset_row_id(preset: AmbientPreset) -> &'static str {
    match preset {
        AmbientPreset::AuroraDrift => "ambient-popover-preset-aurora-drift",
        AmbientPreset::LiquidPlasma => "ambient-popover-preset-liquid-plasma",
        AmbientPreset::BreathingMoire => "ambient-popover-preset-breathing-moire",
        AmbientPreset::LavaFlow => "ambient-popover-preset-lava-flow",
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

/// Renders the full-width `56 px` native GPUI ambient top bar, its downward drop shadow and soft
/// translucent bottom edge feather over `#center-terminal-panel`, and the click-to-pick style/hide popover.
///
/// Mounted after `#center-terminal-panel` inside `.relative()` `center-column` so the drop shadow,
/// translucent bottom fade, and anchored popover layer cleanly over the terminal top edge while
/// leaving pointer events on the fade lip unobstructed.
pub(crate) fn render_ambient_sliver(
    host: &AmbientSliverHost,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_preset = host.preset();
    let frame_source = host.current_frame().map(ImageSource::Render);
    let picker_open = host.is_picker_open();

    let bar = div()
        .id("ambient-wasm-sliver")
        .relative()
        .w_full()
        .h(px(theme::AMBIENT_SLIVER_HEIGHT_PX))
        .bg(rgb(colors.bg_window))
        .border_b_1()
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
        .child(
            div()
                .id("ambient-wasm-canvas-slot")
                .size_full()
                .overflow_hidden()
                .when_some(frame_source, |el, source| {
                    el.child(img(source).size_full().object_fit(ObjectFit::Fill))
                }),
        );

    let mut feather = div()
        .id("ambient-bottom-feather")
        .w_full()
        .flex()
        .flex_col();
    for alpha in AMBIENT_FEATHER_BAND_ALPHAS {
        feather = feather.child(
            div()
                .w_full()
                .h(px(AMBIENT_FEATHER_STRIP_HEIGHT_PX))
                .bg(rgba(rgba_with_alpha(colors.bg_window, alpha))),
        );
    }

    let popover = picker_open.then(|| render_ambient_style_popover(active_preset, colors, cx));

    div()
        .id("ambient-sliver-layer")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .child(bar)
        .child(feather)
        .when_some(popover, |el, card| {
            el.child(
                div()
                    .absolute()
                    .top(px(
                        theme::AMBIENT_SLIVER_HEIGHT_PX + AMBIENT_POPOVER_TOP_GAP_PX
                    ))
                    .left_0()
                    .right_0()
                    .px_2()
                    .flex()
                    .justify_center()
                    .child(card),
            )
        })
}

/// Renders the compact floating GPUI popover anchored beneath `#ambient-wasm-sliver` listing all
/// 4 ambient styles with an active check indicator plus the `Hide Ambient Bar` action.
fn render_ambient_style_popover(
    active_preset: AmbientPreset,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let mut card = div()
        .id("ambient-style-popover")
        .occlude()
        .w(px(AMBIENT_POPOVER_WIDTH_PX))
        .max_w_full()
        .p_1p5()
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .shadow_md()
        .flex()
        .flex_col()
        .gap_0p5()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colors.text_muted))
                .child("Ambient Style"),
        );

    for preset in AmbientPreset::ALL {
        let is_selected = preset == active_preset;
        card = card.child(
            div()
                .id(ambient_preset_row_id(preset))
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_xs()
                .when(is_selected, |el| {
                    el.bg(rgb(colors.bg_surface_active))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                })
                .when(!is_selected, |el| {
                    el.text_color(rgb(colors.text_secondary)).hover(|style| {
                        style
                            .bg(rgb(colors.bg_surface_hover))
                            .text_color(rgb(colors.text_primary))
                    })
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.select_ambient_preset(preset, window, cx);
                    }),
                )
                .child(preset.label())
                .when(is_selected, |el| {
                    el.child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(colors.accent_primary))
                            .child("✓"),
                    )
                }),
        );
    }

    card.child(div().h_px().my_1().bg(rgb(colors.border_subtle)))
        .child(
            div()
                .id("ambient-popover-hide")
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .text_color(rgb(colors.text_primary))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_ambient_sliver(window, cx);
                    }),
                )
                .child("Hide Ambient Bar")
                .child(div().text_color(rgb(colors.text_muted)).child("⌘⇧V")),
        )
}

#[cfg(test)]
mod tests {
    use code_buddy_core::render_ambient_pixel;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn render_ambient_bgra_bytes_matches_native_shader_with_rb_channel_swizzle() -> TestResult {
        for preset in AmbientPreset::ALL {
            let phase_ms = 4_200;
            let bgra = render_ambient_bgra_bytes(preset, phase_ms)
                .ok_or("expected valid BGRA ambient frame")?;
            assert_eq!(bgra.len(), AMBIENT_FRAME_BYTES);

            for (x, y) in [
                (0, 0),
                (AMBIENT_FRAME_WIDTH / 2, AMBIENT_FRAME_HEIGHT / 2),
                (AMBIENT_FRAME_WIDTH - 1, AMBIENT_FRAME_HEIGHT - 1),
            ] {
                let rgba = render_ambient_pixel(
                    preset,
                    x,
                    y,
                    AMBIENT_FRAME_WIDTH,
                    AMBIENT_FRAME_HEIGHT,
                    phase_ms,
                );
                let offset = (y * AMBIENT_FRAME_WIDTH + x) * 4;
                assert_eq!(bgra[offset], rgba[2], "B channel mismatch for {preset:?}");
                assert_eq!(
                    bgra[offset + 1],
                    rgba[1],
                    "G channel mismatch for {preset:?}"
                );
                assert_eq!(
                    bgra[offset + 2],
                    rgba[0],
                    "R channel mismatch for {preset:?}"
                );
                assert_eq!(
                    bgra[offset + 3],
                    rgba[3],
                    "A channel mismatch for {preset:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn host_schedules_24fps_strictly_while_active_and_drops_to_zero_hz_when_idle() -> TestResult {
        let interval = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        let mut host = AmbientSliverHost::new(AmbientSliverState::default(), true);

        assert!(!host.is_visible());
        assert!(!host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(1_000), None);
        assert!(host.current_frame().is_none());

        assert!(host.toggle_visible()?);
        assert!(host.is_visible());
        assert!(host.should_animate_now());
        assert_eq!(host.next_frame_deadline_ms(1_000), Some(1_000));

        assert!(host.advance_frame_if_due(1_000));
        assert!(host.current_frame().is_some());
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

        assert!(!host.toggle_visible()?);
        assert!(!host.is_visible());
        assert!(host.current_frame().is_none());
        assert_eq!(host.next_frame_deadline_ms(11_000), None);
        Ok(())
    }

    #[test]
    fn host_retires_superseded_frames_and_drains_only_unheld_render_images() -> TestResult {
        let interval = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        let mut host = AmbientSliverHost::new(
            AmbientSliverState::new(true, AmbientPreset::AuroraDrift),
            true,
        );

        host.ensure_frame_ready(100);
        let held_first_frame = host
            .current_frame()
            .ok_or("expected initial RenderImage frame")?;
        assert_eq!(Arc::strong_count(&held_first_frame), 2);

        assert!(host.advance_frame_if_due(100 + interval));
        assert_eq!(Arc::strong_count(&held_first_frame), 2);
        assert!(host.drain_droppable_frames().is_empty());

        drop(held_first_frame);
        let drained = host.drain_droppable_frames();
        assert_eq!(drained.len(), 1);
        assert!(host.drain_droppable_frames().is_empty());

        host.set_preset(AmbientPreset::LavaFlow);
        assert_eq!(host.preset(), AmbientPreset::LavaFlow);
        assert_eq!(host.drain_droppable_frames().len(), 1);

        host.set_visible(false)?;
        assert!(host.current_frame().is_none());
        assert_eq!(host.drain_droppable_frames().len(), 1);
        Ok(())
    }

    #[test]
    fn picker_popover_toggles_only_when_visible_and_auto_dismisses_on_hide_blur_or_occlusion()
    -> TestResult {
        let mut host = AmbientSliverHost::new(AmbientSliverState::default(), true);
        assert!(!host.is_picker_open());
        assert!(!host.toggle_picker());
        assert!(!host.set_picker_open(true));

        assert!(host.toggle_visible()?);
        assert!(host.toggle_picker());
        assert!(host.is_picker_open());
        assert!(!host.toggle_picker());
        assert!(!host.is_picker_open());

        assert!(host.set_picker_open(true));
        assert!(host.is_picker_open());

        assert_eq!(host.next_preset(), AmbientPreset::LiquidPlasma);
        assert_eq!(host.prev_preset(), AmbientPreset::AuroraDrift);
        assert_eq!(host.prev_preset(), AmbientPreset::LavaFlow);
        assert!(host.is_picker_open());

        host.set_occluded(true);
        assert!(!host.is_picker_open());
        assert!(!host.toggle_picker());
        host.set_occluded(false);
        assert!(!host.is_picker_open());

        assert!(host.set_picker_open(true));
        host.set_window_active(false);
        assert!(!host.is_picker_open());
        host.set_window_active(true);

        assert!(host.set_picker_open(true));
        assert!(!host.toggle_visible()?);
        assert!(!host.is_picker_open());
        Ok(())
    }

    #[test]
    fn rgba_with_alpha_packs_rgb_and_alpha_and_preset_row_ids_are_unique() {
        assert_eq!(rgba_with_alpha(0x000B_1020, 0x52), 0x0B10_2052);
        assert_eq!(rgba_with_alpha(0xFFFF_FFFF, 0x0A), 0xFFFF_FF0A);
        let ids: Vec<&str> = AmbientPreset::ALL
            .iter()
            .map(|preset| ambient_preset_row_id(*preset))
            .collect();
        let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), AmbientPreset::ALL.len());
        assert_eq!(unique.len(), ids.len());
    }
}
