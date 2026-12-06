use std::sync::Arc;

#[cfg(target_os = "macos")]
use core_video::pixel_buffer::CVPixelBuffer;
#[cfg(target_os = "macos")]
use gpui::surface;
use gpui::{
    BoxShadow, Context, FontWeight, ImageSource, MouseButton, ObjectFit, RenderImage, SharedString,
    div, img, point, prelude::*, px, rgb, rgba,
};
use image::{Frame, RgbaImage};
use owo_mux_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_INTERVAL_MS, AMBIENT_FRAME_WIDTH, AmbientPreset,
    AmbientSliverState, CoreError, CustomAmbientSpec, ThemeColors, render_ambient_frame_bgra,
    render_custom_ambient_frame_bgra,
};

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

/// Native GPUI frame cache, 24 FPS deadline scheduler, and popover state for the top-middle ambient bar.
///
/// On macOS, renders directly in pure Rust via `owo_mux_core::render_ambient_nv12_planes` into a
/// triple-buffered `IOSurface`-backed `420f` `CVPixelBuffer` ring painted via `gpui::surface`,
/// bypassing GPUI's `MetalAtlas` with zero per-frame allocations and zero texture leaks. Falls back
/// cleanly to single-pass BGRA8 `gpui::RenderImage` on CoreVideo errors or non-macOS targets, with
/// strictly 0 Hz idle CPU whenever hidden, paused, occluded, or unfocused.
pub struct AmbientSliverHost {
    /// Pure-Rust visibility and preset selection persisted to `ambient.json`.
    state: AmbientSliverState,
    /// Optional active declarative custom ambient specification overriding `state.preset()`.
    custom_spec: Option<Arc<CustomAmbientSpec>>,
    /// Optional transient hover-preview target rendered live without mutating `state` or `ambient.json`.
    preview_target: Option<AmbientPreviewTarget>,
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
    /// Triple-buffered zero-copy `IOSurface`-backed NV12 `CVPixelBuffer` ring active on macOS while visible.
    #[cfg(target_os = "macos")]
    surface_ring: Option<macos_surface::AmbientSurfaceRing>,
    /// Sticky fallback switch engaged if CoreVideo/IOSurface setup or locking returns an error (`RULE-025`).
    #[cfg(target_os = "macos")]
    surface_fallback_active: bool,
    /// Fallback BGRA8 GPUI `RenderImage` painted into `#ambient-wasm-sliver` on non-macOS or surface error.
    cached_frame: Option<Arc<RenderImage>>,
    /// Tracks whether `cached_frame` was actually presented to GPUI so unpresented frames drop without growing `retired_frames`.
    cached_frame_presented: bool,
    /// Superseded presented `RenderImage`s held until GPUI releases its previous scene-graph clone for safe `cx.drop_image`.
    retired_frames: Vec<Arc<RenderImage>>,
}

impl AmbientSliverHost {
    /// Creates an idle native ambient bar host with zero GPU textures or `IOSurface` buffers allocated until rendered visible.
    pub fn new(initial_state: AmbientSliverState, window_is_active: bool) -> Self {
        Self {
            state: initial_state,
            custom_spec: None,
            preview_target: None,
            window_is_active,
            paused: false,
            occluded: false,
            picker_open: false,
            phase_ms: 0,
            last_frame_at_ms: None,
            #[cfg(target_os = "macos")]
            surface_ring: None,
            #[cfg(target_os = "macos")]
            surface_fallback_active: false,
            cached_frame: None,
            cached_frame_presented: false,
            retired_frames: Vec::new(),
        }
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

    /// Returns whether the click-to-pick ambient style and hide popover is currently open.
    pub const fn is_picker_open(&self) -> bool {
        self.state.is_visible() && !self.occluded && self.picker_open
    }

    /// Returns the currently selected persisted ambient preset.
    pub const fn preset(&self) -> AmbientPreset {
        self.state.preset()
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

    /// Returns a cheap `Arc` clone of the effective custom ambient spec for zero-allocation 24 FPS rendering.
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

    /// Applies a transient built-in preset hover preview without mutating persisted state, immediately refreshing the frame while visible.
    ///
    /// Returns `true` when the effective rendered style changed and callers should repaint `AmbientPanelView`.
    pub fn set_preview_preset(&mut self, preset: AmbientPreset) -> bool {
        let visual_changed = !self.effective_matches(preset, None);
        self.preview_target = Some(AmbientPreviewTarget::Builtin(preset));
        if visual_changed && self.state.is_visible() {
            self.render_and_store_frame();
        }
        visual_changed
    }

    /// Applies a transient custom ambient hover preview without mutating persisted state, immediately refreshing the frame while visible.
    ///
    /// Returns `true` when the effective rendered style changed and callers should repaint `AmbientPanelView`.
    pub fn set_preview_custom_ambient(&mut self, spec: Arc<CustomAmbientSpec>) -> bool {
        let visual_changed = !self.effective_matches(self.state.preset(), Some(spec.as_ref()));
        self.preview_target = Some(AmbientPreviewTarget::Custom(spec));
        if visual_changed && self.state.is_visible() {
            self.render_and_store_frame();
        }
        visual_changed
    }

    /// Clears the active hover preview only if it still targets `preset`, guarding against hover-leave races when moving directly between pills.
    pub fn clear_preview_if_preset(&mut self, preset: AmbientPreset) -> bool {
        if matches!(
            self.preview_target,
            Some(AmbientPreviewTarget::Builtin(active)) if active == preset
        ) {
            self.clear_preview()
        } else {
            false
        }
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
            self.render_and_store_frame();
        }
        visual_changed
    }

    /// Returns `true` strictly when visible, unpaused, unoccluded, and the window is active.
    pub const fn should_animate_now(&self) -> bool {
        self.state.should_animate(self.window_is_active) && !self.occluded && !self.paused
    }

    /// Returns the currently active zero-copy `CVPixelBuffer` surface frame on macOS, if rendered via `IOSurface`.
    #[cfg(target_os = "macos")]
    pub fn current_surface(&self) -> Option<CVPixelBuffer> {
        self.surface_ring
            .as_ref()
            .and_then(macos_surface::AmbientSurfaceRing::current_buffer)
    }

    /// Returns the currently cached fallback BGRA8 `RenderImage` frame, if active.
    pub fn current_frame(&self) -> Option<Arc<RenderImage>> {
        self.cached_frame.clone()
    }

    /// Returns `true` when either a macOS zero-copy `CVPixelBuffer` surface or fallback `RenderImage` is ready.
    pub fn has_ready_frame(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self
            .surface_ring
            .as_ref()
            .is_some_and(macos_surface::AmbientSurfaceRing::has_active_frame)
        {
            return true;
        }
        self.cached_frame.is_some()
    }

    /// Explicitly shows or hides the ambient bar.
    ///
    /// Hiding immediately closes the style popover and releases any `IOSurface` ring or cached
    /// `RenderImage` so zero animation wakeups or GPU memory remain while the bar is off.
    pub fn set_visible(&mut self, visible: bool) -> Result<(), CoreError> {
        self.state.set_visible(visible);
        if visible {
            self.last_frame_at_ms = None;
        } else {
            self.close_runtime();
        }
        Ok(())
    }

    /// Switches to a built-in preset, clears any custom or hover-preview override, and refreshes the cached frame while visible.
    pub fn set_preset(&mut self, preset: AmbientPreset) {
        let visual_changed = !self.effective_matches(preset, None);
        self.preview_target = None;
        self.custom_spec = None;
        self.state.set_preset(preset);
        if self.state.is_visible() && (visual_changed || !self.has_ready_frame()) {
            self.render_and_store_frame();
        }
    }

    /// Activates a declarative custom procedural ambient spec, clears any hover preview, and refreshes the cached frame while visible.
    pub fn set_custom_ambient(&mut self, spec: Arc<CustomAmbientSpec>) {
        let visual_changed = !self.effective_matches(self.state.preset(), Some(spec.as_ref()));
        self.preview_target = None;
        self.state.set_custom_ambient_id(Some(spec.id.clone()));
        self.custom_spec = Some(spec);
        if self.state.is_visible() && (visual_changed || !self.has_ready_frame()) {
            self.render_and_store_frame();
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
            self.render_and_store_frame();
        }
    }

    /// Pauses or resumes the ambient animation clock when the GPUI window loses or regains focus.
    pub fn set_window_active(&mut self, active: bool) {
        if self.window_is_active == active {
            return;
        }
        self.window_is_active = active;
        if !active {
            self.picker_open = false;
            let _ = self.clear_preview();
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

    /// Locks the ambient bar at a deterministic `phase_ms`, pauses playback, and renders a stable initial frame if visible (`PROG-045`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn set_fixed_phase_ms(&mut self, phase_ms: u64) {
        self.phase_ms = phase_ms;
        self.paused = true;
        self.last_frame_at_ms = None;
        if self.state.is_visible() {
            self.render_and_store_frame();
        }
    }

    /// Returns the accumulated ambient animation phase clock in milliseconds.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn phase_ms(&self) -> u64 {
        self.phase_ms
    }

    /// Non-destructively pauses or resumes ambient animation while a full-window modal overlay is open.
    ///
    /// Preserves `state.visible`, `preset`, and `phase_ms` while dismissing any open style popover and hover preview.
    pub fn set_occluded(&mut self, occluded: bool) {
        if self.occluded == occluded {
            return;
        }
        self.occluded = occluded;
        if occluded {
            self.picker_open = false;
            let _ = self.clear_preview();
        }
        self.last_frame_at_ms = None;
    }

    /// Opens or closes the floating style/hide popover, refusing to open while hidden or occluded.
    ///
    /// Closing the popover clears any active hover preview so the committed style is restored.
    /// Returns `true` when the effective open state changed.
    pub fn set_picker_open(&mut self, open: bool) -> bool {
        let next_open = open && self.state.is_visible() && !self.occluded;
        if self.picker_open == next_open {
            return false;
        }
        self.picker_open = next_open;
        if !next_open {
            let _ = self.clear_preview();
        }
        true
    }

    /// Releases the macOS `CVPixelBuffer` ring, retires any fallback `RenderImage`, and clears transient state while retaining persisted settings.
    pub fn close_runtime(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.surface_ring = None;
        }
        self.retire_cached_frame(None);
        self.last_frame_at_ms = None;
        self.picker_open = false;
        self.preview_target = None;
    }

    /// Computes the next monotonic millisecond deadline for a 24 FPS frame update, or `None` for 0 Hz idle CPU.
    pub fn next_frame_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        if !self.should_animate_now() {
            return None;
        }
        if !self.has_ready_frame() {
            return Some(now_ms);
        }
        let interval_ms = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        match self.last_frame_at_ms {
            Some(last_ms) => Some(last_ms.saturating_add(interval_ms)),
            None => Some(now_ms.saturating_add(interval_ms)),
        }
    }

    /// Ensures a surface or fallback `RenderImage` frame is ready for painting and marks fallback frames presented.
    pub fn prepare_frame_for_render(&mut self, now_ms: u64) {
        if !self.state.is_visible() {
            return;
        }
        if !self.prime_initial_frame_if_missing(now_ms)
            && self.should_animate_now()
            && self.last_frame_at_ms.is_none()
        {
            self.last_frame_at_ms = Some(now_ms);
        }
        if self.cached_frame.is_some() {
            self.cached_frame_presented = true;
        }
    }

    /// Advances `phase_ms` and renders a fresh ambient frame (NV12 `CVPixelBuffer` on macOS or BGRA8 `RenderImage` fallback) when the 24 FPS interval has elapsed, returning `true` if the frame changed.
    pub fn advance_frame_if_due(&mut self, now_ms: u64) -> bool {
        if !self.state.is_visible() {
            return false;
        }
        if self.prime_initial_frame_if_missing(now_ms) {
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

    /// Populates the initial frame when missing and anchors `last_frame_at_ms` if animating (`RULE-027`).
    fn prime_initial_frame_if_missing(&mut self, now_ms: u64) -> bool {
        if self.has_ready_frame() {
            return false;
        }
        self.render_and_store_frame();
        if self.should_animate_now() {
            self.last_frame_at_ms = Some(now_ms);
        }
        self.has_ready_frame()
    }

    /// Replaces `cached_frame` with `next`, queueing any previously presented `RenderImage` for deferred GPUI atlas cleanup (`RULE-027`).
    fn retire_cached_frame(&mut self, next: Option<Arc<RenderImage>>) {
        let previous = match next {
            Some(frame) => self.cached_frame.replace(frame),
            None => self.cached_frame.take(),
        };
        if let Some(previous) = previous
            && self.cached_frame_presented
        {
            self.retired_frames.push(previous);
        }
        self.cached_frame_presented = false;
    }

    /// Handles the outcome of a macOS zero-copy surface render, returning `true` on success or latching sticky fallback on error (`RULE-025`).
    #[cfg(target_os = "macos")]
    fn handle_surface_render_result(&mut self, result: Result<(), CoreError>) -> bool {
        match result {
            Ok(()) => true,
            Err(err) => {
                eprintln!(
                    "owo-mux ambient CVPixelBuffer surface unavailable ({err}); falling back to RenderImage"
                );
                self.surface_ring = None;
                self.surface_fallback_active = true;
                false
            }
        }
    }

    /// Renders the effective preset or custom spec into the macOS zero-copy NV12 `CVPixelBuffer` ring, falling back to BGRA8 `RenderImage` on error or non-macOS.
    fn render_and_store_frame(&mut self) {
        let preset = self.effective_preset();
        let custom_spec = self.effective_custom_spec_arc();
        #[cfg(target_os = "macos")]
        if !self.surface_fallback_active {
            let result =
                self.render_into_surface_ring(preset, custom_spec.as_deref(), self.phase_ms);
            if self.handle_surface_render_result(result) {
                return;
            }
        }

        let Some(next_frame) =
            build_ambient_frame_image(preset, custom_spec.as_deref(), self.phase_ms)
        else {
            return;
        };
        self.retire_cached_frame(Some(next_frame));
    }

    /// Lazily allocates the macOS triple-buffered `CVPixelBuffer` ring and renders the active ambient into its next slot.
    #[cfg(target_os = "macos")]
    fn render_into_surface_ring(
        &mut self,
        preset: AmbientPreset,
        custom_spec: Option<&CustomAmbientSpec>,
        phase_ms: u64,
    ) -> Result<(), CoreError> {
        let ring = match self.surface_ring.as_mut() {
            Some(existing) => existing,
            None => {
                let created = macos_surface::AmbientSurfaceRing::new(
                    AMBIENT_FRAME_WIDTH,
                    AMBIENT_FRAME_HEIGHT,
                )?;
                self.surface_ring.insert(created)
            }
        };
        ring.render_next_frame(preset, custom_spec, phase_ms)
    }
}

/// Renders one `AMBIENT_FRAME_WIDTH x AMBIENT_FRAME_HEIGHT` ambient frame directly into BGRA8 bytes in a single pass.
fn render_ambient_bgra_bytes(
    preset: AmbientPreset,
    custom_spec: Option<&CustomAmbientSpec>,
    phase_ms: u64,
) -> Option<Vec<u8>> {
    let mut buffer = vec![0u8; AMBIENT_FRAME_BYTES];
    let written = match custom_spec {
        Some(spec) => render_custom_ambient_frame_bgra(
            spec,
            AMBIENT_FRAME_WIDTH,
            AMBIENT_FRAME_HEIGHT,
            phase_ms,
            &mut buffer,
        )?,
        None => render_ambient_frame_bgra(
            preset,
            AMBIENT_FRAME_WIDTH,
            AMBIENT_FRAME_HEIGHT,
            phase_ms,
            &mut buffer,
        )?,
    };
    if written != AMBIENT_FRAME_BYTES {
        return None;
    }
    Some(buffer)
}

/// macOS zero-copy `IOSurface`-backed `420f` NV12 `CVPixelBuffer` ring rendered via `gpui::surface`.
#[cfg(target_os = "macos")]
mod macos_surface {
    use std::ffi::c_void;
    use std::ptr;
    use std::slice;

    use core_video::image_buffer::CVImageBuffer;
    use core_video::pixel_buffer::{
        CVPixelBuffer, CVPixelBufferRef, kCVPixelBufferIOSurfacePropertiesKey,
        kCVPixelBufferMetalCompatibilityKey, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    };
    use core_video::r#return::{CVReturn, kCVReturnSuccess};
    use owo_mux_core::{
        AmbientPreset, CoreError, CustomAmbientSpec, render_ambient_nv12_planes,
        render_custom_ambient_nv12_planes,
    };

    /// Number of `IOSurface`-backed `CVPixelBuffer` slots rotated per frame so CPU writes never race Metal reads.
    pub(super) const AMBIENT_SURFACE_RING_SIZE: usize = 3;
    /// CoreVideo lock flag (`0`) enabling read-write CPU access to locked plane addresses.
    const CV_LOCK_READ_WRITE: u64 = 0;
    /// Plane index of the full-resolution `R8Unorm` luma (`Y`) plane in NV12 (`420f`).
    const NV12_LUMA_PLANE: usize = 0;
    /// Plane index of the half-resolution interleaved `RG8Unorm` chroma (`CbCr`) plane in NV12 (`420f`).
    const NV12_CHROMA_PLANE: usize = 1;
    /// Expected number of planes in a bi-planar `420f` `CVPixelBuffer`.
    const NV12_EXPECTED_PLANES: usize = 2;

    /// Number of key/value attribute entries passed to `CVPixelBufferCreate` (`IOSurfaceProperties` + `MetalCompatibility`).
    const PIXEL_BUFFER_ATTR_COUNT: usize = 2;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        /// CoreFoundation singleton boolean `true` constant (`CoreFoundation.framework`).
        static kCFBooleanTrue: *const c_void;
        /// Standard CoreFoundation dictionary key callbacks table (`CoreFoundation.framework`).
        static kCFTypeDictionaryKeyCallBacks: c_void;
        /// Standard CoreFoundation dictionary value callbacks table (`CoreFoundation.framework`).
        static kCFTypeDictionaryValueCallBacks: c_void;

        /// Allocates an immutable CoreFoundation dictionary following the Create rule (`CoreFoundation.framework`).
        ///
        /// # Safety
        /// `keys` and `values` must point to at least `num_values` valid `CFTypeRef` pointers (or be null when `num_values == 0`).
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;

        /// Decrements the retain count of a non-null owned `CFTypeRef` (`CoreFoundation.framework`).
        ///
        /// # Safety
        /// `cf` must be a non-null owned CoreFoundation reference not used after this release.
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        /// Allocates a CoreVideo pixel buffer following the Create rule (`CoreVideo.framework`).
        ///
        /// # Safety
        /// `pixel_buffer_attributes` must be null or a valid `CFDictionaryRef`, and `pixel_buffer_out` must be a valid writable pointer.
        fn CVPixelBufferCreate(
            allocator: *const c_void,
            width: usize,
            height: usize,
            pixel_format_type: u32,
            pixel_buffer_attributes: *const c_void,
            pixel_buffer_out: *mut CVPixelBufferRef,
        ) -> CVReturn;

        /// Returns the borrowed `IOSurfaceRef` backing `pixel_buffer`, or null if unbacked (`CoreVideo.framework`).
        ///
        /// # Safety
        /// `pixel_buffer` must be a valid `CVPixelBufferRef`; the returned pointer follows the Get rule and must never be released.
        fn CVPixelBufferGetIOSurface(pixel_buffer: CVPixelBufferRef) -> *const c_void;
    }

    /// RAII wrapper around an owned `CFDictionaryRef` guaranteeing `CFRelease` runs on every exit path.
    struct OwnedCfDictionary(*const c_void);

    impl OwnedCfDictionary {
        /// Wraps a newly created CoreFoundation dictionary pointer, returning an error if null.
        fn from_raw(ptr: *const c_void, context: &str) -> Result<Self, CoreError> {
            if ptr.is_null() {
                return Err(CoreError::backend(
                    context,
                    "CoreFoundation returned null CFDictionaryRef",
                ));
            }
            Ok(Self(ptr))
        }

        /// Returns the borrowed raw `CFDictionaryRef` without transferring ownership.
        fn as_raw(&self) -> *const c_void {
            self.0
        }
    }

    impl Drop for OwnedCfDictionary {
        /// Releases the owned non-null `CFDictionaryRef` allocated by `CFDictionaryCreate`.
        ///
        /// # Safety
        /// `OwnedCfDictionary::from_raw` rejects null pointers and transfers exclusive Create-rule ownership.
        fn drop(&mut self) {
            unsafe {
                CFRelease(self.0);
            }
        }
    }

    /// RAII lock guard ensuring `CVPixelBufferUnlockBaseAddress` always balances a successful lock.
    struct PixelBufferWriteLock<'a> {
        /// Borrowed pixel buffer currently locked for CPU writes.
        buffer: &'a CVPixelBuffer,
        /// Tracks whether `unlock` already completed explicitly so `Drop` never double-unlocks.
        unlocked: bool,
    }

    impl<'a> PixelBufferWriteLock<'a> {
        /// Locks `buffer` for CPU read-write access, returning a guard that unlocks automatically on drop.
        fn acquire(buffer: &'a CVPixelBuffer) -> Result<Self, CoreError> {
            let status = buffer.lock_base_address(CV_LOCK_READ_WRITE);
            if status != kCVReturnSuccess {
                return Err(CoreError::backend(
                    "CVPixelBufferLockBaseAddress",
                    format!("CoreVideo returned status {status}"),
                ));
            }
            Ok(Self {
                buffer,
                unlocked: false,
            })
        }

        /// Explicitly unlocks `buffer` and propagates any non-zero `CVReturn` error.
        fn unlock(mut self) -> Result<(), CoreError> {
            let status = self.buffer.unlock_base_address(CV_LOCK_READ_WRITE);
            self.unlocked = true;
            if status != kCVReturnSuccess {
                return Err(CoreError::backend(
                    "CVPixelBufferUnlockBaseAddress",
                    format!("CoreVideo returned status {status}"),
                ));
            }
            Ok(())
        }
    }

    impl Drop for PixelBufferWriteLock<'_> {
        /// Unlocks the pixel buffer on early-return or unwind, logging any non-success `CVReturn` (`RULE-025`).
        fn drop(&mut self) {
            if !self.unlocked {
                let status = self.buffer.unlock_base_address(CV_LOCK_READ_WRITE);
                if status != kCVReturnSuccess {
                    eprintln!(
                        "owo-mux ambient CVPixelBufferUnlockBaseAddress failed during drop (status {status})"
                    );
                }
            }
        }
    }

    /// Allocates one `IOSurface`-backed, Metal-compatible `420f` full-range NV12 `CVPixelBuffer`.
    ///
    /// Checks `CVPixelBufferGetIOSurface` directly (avoiding `core-video 0.4.3`'s `get_io_surface()`
    /// create-rule over-release bug) while unconditionally wrapping the owned buffer so no leaks occur.
    ///
    /// # Safety
    /// All FFI calls pass valid CoreFoundation/CoreVideo static constants, stack-owned key/value pointer
    /// arrays matching `attr_count`, and transfer `CVPixelBufferCreate`'s Create-rule reference immediately
    /// to `CVImageBuffer::wrap_under_create_rule`.
    pub(super) fn create_iosurface_nv12_pixel_buffer(
        width: usize,
        height: usize,
    ) -> Result<CVPixelBuffer, CoreError> {
        let iosurface_props = OwnedCfDictionary::from_raw(
            unsafe {
                CFDictionaryCreate(
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
                )
            },
            "CFDictionaryCreate(iosurface_props)",
        )?;

        let keys: [*const c_void; PIXEL_BUFFER_ATTR_COUNT] = unsafe {
            [
                kCVPixelBufferIOSurfacePropertiesKey.cast(),
                kCVPixelBufferMetalCompatibilityKey.cast(),
            ]
        };
        let values: [*const c_void; PIXEL_BUFFER_ATTR_COUNT] =
            [iosurface_props.as_raw(), unsafe { kCFBooleanTrue }];
        let attr_count = isize::try_from(keys.len()).map_err(|_| {
            CoreError::backend(
                "CFDictionaryCreate(pixel_buffer_attrs)",
                "attribute count overflowed CFIndex",
            )
        })?;
        let attrs = OwnedCfDictionary::from_raw(
            unsafe {
                CFDictionaryCreate(
                    ptr::null(),
                    keys.as_ptr(),
                    values.as_ptr(),
                    attr_count,
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
                )
            },
            "CFDictionaryCreate(pixel_buffer_attrs)",
        )?;

        let mut raw_buffer: CVPixelBufferRef = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferCreate(
                ptr::null(),
                width,
                height,
                kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                attrs.as_raw(),
                &mut raw_buffer,
            )
        };
        if status != kCVReturnSuccess || raw_buffer.is_null() {
            return Err(CoreError::backend(
                "CVPixelBufferCreate",
                format!("CoreVideo returned status {status}"),
            ));
        }

        let has_iosurface = unsafe { !CVPixelBufferGetIOSurface(raw_buffer).is_null() };
        let image_buffer = unsafe { CVImageBuffer::wrap_under_create_rule(raw_buffer) };
        let pixel_buffer = image_buffer
            .downcast_into::<CVPixelBuffer>()
            .ok_or_else(|| {
                CoreError::backend(
                    "CVPixelBufferCreate",
                    "CoreVideo buffer failed CVPixelBuffer runtime type check",
                )
            })?;
        if !has_iosurface {
            return Err(CoreError::backend(
                "CVPixelBufferCreate",
                "allocated NV12 CVPixelBuffer is missing IOSurface backing",
            ));
        }
        Ok(pixel_buffer)
    }

    /// Triple-buffered zero-copy `IOSurface` NV12 `CVPixelBuffer` ring for 24 FPS ambient rendering.
    pub(super) struct AmbientSurfaceRing {
        /// Fixed triple-buffered `CVPixelBuffer` slots reused across frames with zero heap allocations.
        buffers: [CVPixelBuffer; AMBIENT_SURFACE_RING_SIZE],
        /// Pixel width of every buffer in the ring.
        width: usize,
        /// Pixel height of every buffer in the ring.
        height: usize,
        /// Index of the most recently populated buffer ready for `gpui::surface`, or `None` before first write.
        active_slot: Option<usize>,
        /// Next ring slot index to overwrite on the next rendered frame (`0..3` round-robin).
        next_write_slot: usize,
    }

    impl AmbientSurfaceRing {
        /// Allocates all 3 `IOSurface`-backed `420f` `CVPixelBuffer` slots for `width x height`.
        pub(super) fn new(width: usize, height: usize) -> Result<Self, CoreError> {
            let b0 = create_iosurface_nv12_pixel_buffer(width, height)?;
            let b1 = create_iosurface_nv12_pixel_buffer(width, height)?;
            let b2 = create_iosurface_nv12_pixel_buffer(width, height)?;
            Ok(Self {
                buffers: [b0, b1, b2],
                width,
                height,
                active_slot: None,
                next_write_slot: 0,
            })
        }

        /// Returns `true` once at least one frame has been rendered into the ring.
        pub(super) const fn has_active_frame(&self) -> bool {
            self.active_slot.is_some()
        }

        /// Returns a cheap `CFRetain` clone of the most recently written `CVPixelBuffer` for `gpui::surface`.
        pub(super) fn current_buffer(&self) -> Option<CVPixelBuffer> {
            self.active_slot.map(|slot| self.buffers[slot].clone())
        }

        /// Locks the next ring slot, synthesizes NV12 planes in place, unlocks, and publishes the slot.
        pub(super) fn render_next_frame(
            &mut self,
            preset: AmbientPreset,
            custom_spec: Option<&CustomAmbientSpec>,
            phase_ms: u64,
        ) -> Result<(), CoreError> {
            let slot = self.next_write_slot;
            let buffer = &self.buffers[slot];
            write_nv12_frame_to_buffer(
                buffer,
                preset,
                custom_spec,
                self.width,
                self.height,
                phase_ms,
            )?;
            self.active_slot = Some(slot);
            self.next_write_slot = (slot + 1) % AMBIENT_SURFACE_RING_SIZE;
            Ok(())
        }
    }

    /// Locks `buffer`, validates plane geometry and non-overlapping base pointers, and writes NV12 planes in place.
    ///
    /// # Safety
    /// Plane slices are created only while `PixelBufferWriteLock` holds the CoreVideo base-address lock,
    /// after verifying non-null pointers, exact plane dimensions, minimum row strides, and disjoint address ranges.
    fn write_nv12_frame_to_buffer(
        buffer: &CVPixelBuffer,
        preset: AmbientPreset,
        custom_spec: Option<&CustomAmbientSpec>,
        width: usize,
        height: usize,
        phase_ms: u64,
    ) -> Result<(), CoreError> {
        let lock = PixelBufferWriteLock::acquire(buffer)?;
        if !buffer.is_planar() || buffer.get_plane_count() < NV12_EXPECTED_PLANES {
            return Err(CoreError::backend(
                "CVPixelBuffer",
                "NV12 buffer is not bi-planar",
            ));
        }

        let y_w = buffer.get_width_of_plane(NV12_LUMA_PLANE);
        let y_h = buffer.get_height_of_plane(NV12_LUMA_PLANE);
        let y_stride = buffer.get_bytes_per_row_of_plane(NV12_LUMA_PLANE);
        let c_w = buffer.get_width_of_plane(NV12_CHROMA_PLANE);
        let c_h = buffer.get_height_of_plane(NV12_CHROMA_PLANE);
        let c_stride = buffer.get_bytes_per_row_of_plane(NV12_CHROMA_PLANE);

        if y_w != width || y_h != height || c_w != width / 2 || c_h != height / 2 {
            return Err(CoreError::backend(
                "CVPixelBuffer",
                format!(
                    "unexpected NV12 plane dimensions Y={y_w}x{y_h} CbCr={c_w}x{c_h} for {width}x{height}"
                ),
            ));
        }
        if y_stride < width || c_stride < width {
            return Err(CoreError::backend(
                "CVPixelBuffer",
                format!("NV12 strides too small (Y={y_stride}, CbCr={c_stride}) for width={width}"),
            ));
        }

        let y_len = y_stride
            .checked_mul(y_h)
            .ok_or_else(|| CoreError::backend("CVPixelBuffer", "Y plane byte length overflow"))?;
        let c_len = c_stride.checked_mul(c_h).ok_or_else(|| {
            CoreError::backend("CVPixelBuffer", "CbCr plane byte length overflow")
        })?;
        if y_len > isize::MAX as usize || c_len > isize::MAX as usize {
            return Err(CoreError::backend(
                "CVPixelBuffer",
                format!("NV12 plane byte lengths exceed isize::MAX (Y={y_len}, CbCr={c_len})"),
            ));
        }

        let y_ptr = unsafe { buffer.get_base_address_of_plane(NV12_LUMA_PLANE) }.cast::<u8>();
        let c_ptr = unsafe { buffer.get_base_address_of_plane(NV12_CHROMA_PLANE) }.cast::<u8>();
        if y_ptr.is_null() || c_ptr.is_null() {
            return Err(CoreError::backend(
                "CVPixelBuffer",
                "locked NV12 plane returned null base address",
            ));
        }

        let y_addr = y_ptr as usize;
        let c_addr = c_ptr as usize;
        let y_end = y_addr
            .checked_add(y_len)
            .ok_or_else(|| CoreError::backend("CVPixelBuffer", "Y plane address range overflow"))?;
        let c_end = c_addr.checked_add(c_len).ok_or_else(|| {
            CoreError::backend("CVPixelBuffer", "CbCr plane address range overflow")
        })?;
        if y_addr < c_end && c_addr < y_end {
            return Err(CoreError::backend(
                "CVPixelBuffer",
                "NV12 Y and CbCr plane memory ranges overlap",
            ));
        }

        let (y_slice, c_slice) = unsafe {
            (
                slice::from_raw_parts_mut(y_ptr, y_len),
                slice::from_raw_parts_mut(c_ptr, c_len),
            )
        };
        let rendered = match custom_spec {
            Some(spec) => render_custom_ambient_nv12_planes(
                spec, width, height, phase_ms, y_slice, y_stride, c_slice, c_stride,
            ),
            None => render_ambient_nv12_planes(
                preset, width, height, phase_ms, y_slice, y_stride, c_slice, c_stride,
            ),
        };
        rendered.ok_or_else(|| {
            CoreError::backend(
                "render_ambient_nv12_planes",
                "failed to synthesize NV12 planes into CVPixelBuffer",
            )
        })?;

        lock.unlock()
    }
}

/// Wraps a rendered BGRA8 ambient frame into a single-frame GPUI `RenderImage` (`RULE-027`).
pub(crate) fn build_ambient_frame_image(
    preset: AmbientPreset,
    custom_spec: Option<&CustomAmbientSpec>,
    phase_ms: u64,
) -> Option<Arc<RenderImage>> {
    let bgra = render_ambient_bgra_bytes(preset, custom_spec, phase_ms)?;
    let width = u32::try_from(AMBIENT_FRAME_WIDTH).ok()?;
    let height = u32::try_from(AMBIENT_FRAME_HEIGHT).ok()?;
    let image = RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

/// Returns the vertical offset in logical pixels anchoring `#ambient-style-popover` below the `56 px` Ambient bar.
pub(crate) const fn ambient_popover_overlay_top_px() -> f32 {
    theme::AMBIENT_SLIVER_HEIGHT_PX + AMBIENT_POPOVER_TOP_GAP_PX
}

/// Returns the stable GPUI element identifier for a preset option row inside `#ambient-style-popover`.
const fn ambient_preset_row_id(preset: AmbientPreset) -> &'static str {
    match preset {
        AmbientPreset::AuroraDrift => "ambient-popover-preset-aurora-drift",
        AmbientPreset::LiquidPlasma => "ambient-popover-preset-liquid-plasma",
        AmbientPreset::BreathingMoire => "ambient-popover-preset-breathing-moire",
        AmbientPreset::LavaFlow => "ambient-popover-preset-lava-flow",
        AmbientPreset::Aquarium => "ambient-popover-preset-aquarium",
        AmbientPreset::Space => "ambient-popover-preset-space",
        AmbientPreset::AssemblyLine => "ambient-popover-preset-assembly-line",
        AmbientPreset::CorridorCrawl => "ambient-popover-preset-corridor-crawl",
        AmbientPreset::TorchlitDungeon => "ambient-popover-preset-torchlit-dungeon",
        AmbientPreset::RainOnGlass => "ambient-popover-preset-rain-on-glass",
        AmbientPreset::KoiPond => "ambient-popover-preset-koi-pond",
        AmbientPreset::SolarEclipse => "ambient-popover-preset-solar-eclipse",
        AmbientPreset::NeonSkyline => "ambient-popover-preset-neon-skyline",
        AmbientPreset::CampfireNight => "ambient-popover-preset-campfire-night",
        AmbientPreset::GameOfLife => "ambient-popover-preset-game-of-life",
        AmbientPreset::BoidsFlock => "ambient-popover-preset-boids-flock",
        AmbientPreset::Sandpile => "ambient-popover-preset-sandpile",
        AmbientPreset::WaveTank => "ambient-popover-preset-wave-tank",
        AmbientPreset::ReactionDiffusion => "ambient-popover-preset-reaction-diffusion",
        AmbientPreset::AntColony => "ambient-popover-preset-ant-colony",
        AmbientPreset::GravityOrbits => "ambient-popover-preset-gravity-orbits",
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

/// Renders the full-width `56 px` native GPUI ambient top bar inside `AmbientPanelView`'s
/// `AnyView::cached` bounds.
///
/// The root `#ambient-sliver-layer` stays `.relative().size_full()` (never `.absolute()`) so
/// GPUI's `AnyView::cached` `layout_as_root(bounds.size)` fills the full cached width and height.
/// The floating `#ambient-style-popover` is rendered separately via
/// `render_ambient_style_popover_overlay` so it is never clipped to the `56 px` bar bounds.
pub(crate) fn render_ambient_sliver(
    host: &AmbientSliverHost,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    #[cfg(target_os = "macos")]
    let surface_frame = host.current_surface();
    let frame_source = host.current_frame().map(ImageSource::Render);

    let mut canvas_slot = div()
        .id("ambient-wasm-canvas-slot")
        .size_full()
        .overflow_hidden();

    #[cfg(target_os = "macos")]
    if let Some(cv_pixel_buffer) = surface_frame {
        canvas_slot = canvas_slot.child(
            surface(cv_pixel_buffer)
                .size_full()
                .object_fit(ObjectFit::Fill),
        );
    } else if let Some(source) = frame_source {
        canvas_slot = canvas_slot.child(img(source).size_full().object_fit(ObjectFit::Fill));
    }

    #[cfg(not(target_os = "macos"))]
    if let Some(source) = frame_source {
        canvas_slot = canvas_slot.child(img(source).size_full().object_fit(ObjectFit::Fill));
    }

    let bar = div()
        .id("ambient-wasm-sliver")
        .relative()
        .size_full()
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
        .child(canvas_slot);

    div()
        .id("ambient-sliver-layer")
        .relative()
        .size_full()
        .child(bar)
}

/// Renders the floating `#ambient-style-popover` anchored directly below the `56 px` Ambient bar
/// inside `#center-column` (outside `AmbientPanelView`'s `AnyView::cached` bounds so it is never clipped).
pub(crate) fn render_ambient_style_popover_overlay(
    host: &AmbientSliverHost,
    custom_ambients: &[(&str, &str)],
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let active_preset = host.preset();
    let active_custom_id = host.custom_ambient_id();
    let card =
        render_ambient_style_popover(active_preset, active_custom_id, custom_ambients, colors, cx);

    div()
        .id("ambient-style-popover-layer")
        .absolute()
        .top(px(ambient_popover_overlay_top_px()))
        .left_0()
        .right_0()
        .px_2()
        .flex()
        .justify_center()
        .child(card)
}

/// Renders the compact floating GPUI popover anchored beneath `#ambient-wasm-sliver` listing all
/// built-in and saved custom ambient styles with an active check indicator plus the `Hide Ambient Bar` action.
fn render_ambient_style_popover(
    active_preset: AmbientPreset,
    active_custom_id: Option<&str>,
    custom_ambients: &[(&str, &str)],
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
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
        let is_selected = active_custom_id.is_none() && preset == active_preset;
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
                .on_hover(cx.listener(move |shell, hovered: &bool, _window, cx| {
                    if *hovered {
                        shell.preview_ambient_preset(preset, cx);
                    } else {
                        shell.clear_ambient_preset_preview(preset, cx);
                    }
                }))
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

    if !custom_ambients.is_empty() {
        card = card
            .child(div().h_px().my_1().bg(rgb(colors.border_subtle)))
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_muted))
                    .child("Custom"),
            );
        for &(id, label) in custom_ambients {
            let is_selected = active_custom_id == Some(id);
            let id_for_hover = id.to_string();
            let id_owned = id.to_string();
            let label_owned = label.to_string();
            card = card.child(
                div()
                    .id(SharedString::from(format!("ambient-popover-custom-{id}")))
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
                    .on_hover(cx.listener(move |shell, hovered: &bool, _window, cx| {
                        if *hovered {
                            shell.preview_custom_ambient(&id_for_hover, cx);
                        } else {
                            shell.clear_custom_ambient_preview(&id_for_hover, cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.select_custom_ambient(&id_owned, window, cx);
                        }),
                    )
                    .child(label_owned)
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
    use owo_mux_core::render_ambient_pixel;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn render_ambient_bgra_bytes_matches_native_shader_with_rb_channel_swizzle() -> TestResult {
        for preset in AmbientPreset::ALL {
            let phase_ms = 4_200;
            let bgra = render_ambient_bgra_bytes(preset, None, phase_ms)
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
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_host_uses_triple_buffered_iosurface_nv12_ring_with_zero_atlas_churn() -> TestResult {
        use core_video::pixel_buffer::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;

        let interval = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        let mut host = AmbientSliverHost::new(
            AmbientSliverState::new(true, AmbientPreset::AuroraDrift),
            true,
        );
        assert!(host.current_surface().is_none());
        assert!(host.current_frame().is_none());

        host.prepare_frame_for_render(100);
        let buf0 = host
            .current_surface()
            .ok_or("expected macOS CVPixelBuffer surface on first render")?;
        assert!(host.current_frame().is_none());
        assert_eq!(buf0.get_width(), AMBIENT_FRAME_WIDTH);
        assert_eq!(buf0.get_height(), AMBIENT_FRAME_HEIGHT);
        assert_eq!(
            buf0.get_pixel_format(),
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        );
        assert!(buf0.is_planar());
        assert_eq!(buf0.get_plane_count(), 2);

        assert!(host.advance_frame_if_due(100 + interval));
        let buf1 = host
            .current_surface()
            .ok_or("expected second ring slot CVPixelBuffer")?;
        assert!(host.advance_frame_if_due(100 + interval * 2));
        let buf2 = host
            .current_surface()
            .ok_or("expected third ring slot CVPixelBuffer")?;
        assert!(host.advance_frame_if_due(100 + interval * 3));
        let buf3 = host
            .current_surface()
            .ok_or("expected ring wraparound to first slot")?;

        assert_ne!(buf0, buf1);
        assert_ne!(buf1, buf2);
        assert_ne!(buf0, buf2);
        assert_eq!(buf0, buf3);
        assert!(host.drain_droppable_frames().is_empty());

        host.set_visible(false)?;
        assert!(host.current_surface().is_none());
        assert!(!host.has_ready_frame());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_surface_error_releases_ring_and_latches_render_image_fallback() -> TestResult {
        let interval = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        let invalid_err = match macos_surface::AmbientSurfaceRing::new(0, 0) {
            Ok(_) => {
                return Err(
                    "expected CoreVideo to reject 0x0 NV12 CVPixelBuffer allocation".into(),
                );
            }
            Err(err) => err,
        };

        let mut host = AmbientSliverHost::new(
            AmbientSliverState::new(true, AmbientPreset::AuroraDrift),
            true,
        );
        host.prepare_frame_for_render(100);
        assert!(host.current_surface().is_some());
        assert!(host.current_frame().is_none());

        assert!(!host.handle_surface_render_result(Err(invalid_err)));
        assert!(host.surface_fallback_active);
        assert!(host.current_surface().is_none());

        assert!(host.advance_frame_if_due(100 + interval));
        assert!(host.current_surface().is_none());
        assert!(host.current_frame().is_some());

        host.prepare_frame_for_render(100 + interval);
        assert!(host.advance_frame_if_due(100 + interval * 2));
        assert!(host.current_surface().is_none());
        assert!(host.current_frame().is_some());
        assert_eq!(host.drain_droppable_frames().len(), 1);
        Ok(())
    }

    #[test]
    fn host_retires_presented_frames_only_and_bounds_retired_queue_when_render_pauses() -> TestResult
    {
        let interval = u64::from(AMBIENT_FRAME_INTERVAL_MS);
        let mut host = AmbientSliverHost::new(
            AmbientSliverState::new(true, AmbientPreset::AuroraDrift),
            true,
        );
        #[cfg(target_os = "macos")]
        {
            host.surface_fallback_active = true;
        }

        host.prepare_frame_for_render(100);
        let held_first_frame = host
            .current_frame()
            .ok_or("expected initial RenderImage frame")?;
        assert_eq!(Arc::strong_count(&held_first_frame), 2);

        assert!(host.advance_frame_if_due(100 + interval));
        assert_eq!(Arc::strong_count(&held_first_frame), 2);
        assert!(host.drain_droppable_frames().is_empty());

        for step in 2..=100 {
            assert!(host.advance_frame_if_due(100 + interval * step));
        }
        assert_eq!(
            host.retired_frames.len(),
            1,
            "unpresented frames during display sleep must not accumulate in retired_frames"
        );

        drop(held_first_frame);
        let drained = host.drain_droppable_frames();
        assert_eq!(drained.len(), 1);
        assert!(host.drain_droppable_frames().is_empty());

        host.prepare_frame_for_render(10_000);
        host.set_preset(AmbientPreset::LavaFlow);
        assert_eq!(host.preset(), AmbientPreset::LavaFlow);
        assert_eq!(host.drain_droppable_frames().len(), 1);

        host.prepare_frame_for_render(10_000);
        host.set_visible(false)?;
        assert!(host.current_frame().is_none());
        assert_eq!(host.drain_droppable_frames().len(), 1);
        Ok(())
    }

    #[test]
    fn picker_popover_opens_only_when_visible_and_auto_dismisses_on_hide_blur_or_occlusion()
    -> TestResult {
        let mut host = AmbientSliverHost::new(AmbientSliverState::default(), true);
        assert!(!host.is_picker_open());
        assert!(!host.set_picker_open(true));

        host.set_visible(true)?;
        assert!(host.set_picker_open(true));
        assert!(host.is_picker_open());
        assert!(host.set_picker_open(false));
        assert!(!host.is_picker_open());

        assert!(host.set_picker_open(true));
        assert!(host.is_picker_open());

        host.set_preset(host.preset().next());
        assert_eq!(host.preset(), AmbientPreset::LiquidPlasma);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::AuroraDrift);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::GravityOrbits);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::AntColony);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::ReactionDiffusion);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::WaveTank);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::Sandpile);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::BoidsFlock);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::GameOfLife);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::CampfireNight);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::NeonSkyline);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::SolarEclipse);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::KoiPond);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::RainOnGlass);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::TorchlitDungeon);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::CorridorCrawl);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::AssemblyLine);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::Space);
        host.set_preset(host.preset().prev());
        assert_eq!(host.preset(), AmbientPreset::Aquarium);
        assert!(host.is_picker_open());

        host.set_occluded(true);
        assert!(!host.is_picker_open());
        assert!(!host.set_picker_open(true));
        host.set_occluded(false);
        assert!(!host.is_picker_open());

        assert!(host.set_picker_open(true));
        host.set_window_active(false);
        assert!(!host.is_picker_open());
        host.set_window_active(true);

        assert!(host.set_picker_open(true));
        host.set_visible(false)?;
        assert!(!host.is_picker_open());
        Ok(())
    }

    #[test]
    fn preset_row_ids_are_unique_across_all_ambient_presets() {
        let ids: Vec<&str> = AmbientPreset::ALL
            .iter()
            .map(|preset| ambient_preset_row_id(*preset))
            .collect();
        let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), AmbientPreset::ALL.len());
        assert_eq!(unique.len(), ids.len());
    }

    #[test]
    fn host_renders_custom_declarative_ambient_in_nv12_and_bgra_fallback_modes() -> TestResult {
        let spec = CustomAmbientSpec::parse_json(
            r##"{"version":1,"id":"sunset_waves","label":"Sunset Waves","speed":1.0,"gradient":[{"pos":0.0,"color":"#12091E"},{"pos":1.0,"color":"#3B1740"}],"layers":[{"kind":"wave","color":"#F97316","amplitude":0.4,"frequency":1.6,"speed":0.8,"opacity":0.55}],"particles":[{"motion":"drift","color":"#FDE047","count":6,"size":0.04,"speed":0.4,"opacity":0.7}],"events":[{"kind":"streak","color":"#FFFFFF","period_ms":3000,"duration_ms":600,"intensity":0.8}]}"##,
        )?;
        let spec_arc = Arc::new(spec);
        let interval = u64::from(AMBIENT_FRAME_INTERVAL_MS);

        let mut host = AmbientSliverHost::new(
            AmbientSliverState::new(true, AmbientPreset::AuroraDrift),
            true,
        );
        host.set_custom_ambient(Arc::clone(&spec_arc));
        assert_eq!(host.custom_ambient_id(), Some("sunset_waves"));

        host.prepare_frame_for_render(100);
        #[cfg(target_os = "macos")]
        {
            assert!(host.current_surface().is_some());
            assert!(host.advance_frame_if_due(100 + interval));
            assert!(host.current_surface().is_some());
            host.surface_ring = None;
            host.surface_fallback_active = true;
        }
        host.prepare_frame_for_render(100 + interval * 2);
        assert!(host.current_frame().is_some());

        host.set_preset(AmbientPreset::Space);
        assert_eq!(host.custom_ambient_id(), None);
        assert_eq!(host.preset(), AmbientPreset::Space);
        Ok(())
    }

    #[test]
    fn hover_preview_lifecycle_preserves_persisted_state_guards_leave_race_and_clears_on_commit_or_dismiss()
    -> TestResult {
        let custom_spec = Arc::new(CustomAmbientSpec::parse_json(
            r##"{"version":1,"id":"sunset_waves","label":"Sunset Waves","speed":1.0,"gradient":[{"pos":0.0,"color":"#12091E"},{"pos":1.0,"color":"#3B1740"}],"layers":[{"kind":"wave","color":"#F97316","amplitude":0.4,"frequency":1.6,"speed":0.8,"opacity":0.55}],"particles":[],"events":[]}"##,
        )?);
        let committed_state = AmbientSliverState::new(true, AmbientPreset::AuroraDrift);
        let mut host = AmbientSliverHost::new(committed_state.clone(), true);

        assert!(!host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::AuroraDrift);
        assert!(host.effective_custom_spec().is_none());

        assert!(host.set_preview_preset(AmbientPreset::Space));
        assert!(host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::Space);
        assert_eq!(host.preset(), AmbientPreset::AuroraDrift);
        assert_eq!(host.state(), committed_state);

        assert!(host.set_preview_preset(AmbientPreset::Aquarium));
        assert!(!host.clear_preview_if_preset(AmbientPreset::Space));
        assert!(host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::Aquarium);

        assert!(host.clear_preview_if_preset(AmbientPreset::Aquarium));
        assert!(!host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::AuroraDrift);
        assert_eq!(host.state(), committed_state);

        assert!(host.set_preview_custom_ambient(Arc::clone(&custom_spec)));
        assert!(host.is_previewing());
        assert_eq!(host.effective_custom_spec(), Some(custom_spec.as_ref()));
        assert_eq!(host.custom_ambient_id(), None);
        assert_eq!(host.state(), committed_state);

        assert!(!host.clear_preview_if_custom("other_custom"));
        assert_eq!(host.effective_custom_spec(), Some(custom_spec.as_ref()));
        assert!(host.clear_preview_if_custom("sunset_waves"));
        assert!(!host.is_previewing());
        assert!(host.effective_custom_spec().is_none());
        assert_eq!(host.effective_preset(), AmbientPreset::AuroraDrift);

        host.set_custom_ambient(Arc::clone(&custom_spec));
        assert_eq!(host.custom_ambient_id(), Some("sunset_waves"));
        assert!(host.set_preview_preset(AmbientPreset::LavaFlow));
        assert!(host.effective_custom_spec().is_none());
        assert_eq!(host.effective_preset(), AmbientPreset::LavaFlow);
        assert_eq!(host.custom_ambient_id(), Some("sunset_waves"));

        host.set_preset(AmbientPreset::LavaFlow);
        assert!(!host.is_previewing());
        assert_eq!(host.preset(), AmbientPreset::LavaFlow);
        assert_eq!(host.custom_ambient_id(), None);
        assert!(host.effective_custom_spec().is_none());

        assert!(host.set_picker_open(true));
        assert!(host.set_preview_preset(AmbientPreset::Space));
        assert!(host.set_picker_open(false));
        assert!(!host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::LavaFlow);

        assert!(host.set_preview_preset(AmbientPreset::Aquarium));
        host.set_occluded(true);
        assert!(!host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::LavaFlow);
        host.set_occluded(false);

        assert!(host.set_preview_preset(AmbientPreset::Space));
        host.set_window_active(false);
        assert!(!host.is_previewing());
        assert_eq!(host.effective_preset(), AmbientPreset::LavaFlow);
        Ok(())
    }

    #[test]
    fn unfocused_visible_host_renders_live_preview_frame_immediately_without_mutating_state()
    -> TestResult {
        let initial = AmbientSliverState::new(true, AmbientPreset::AuroraDrift);
        let mut host = AmbientSliverHost::new(initial.clone(), false);
        #[cfg(target_os = "macos")]
        {
            host.surface_fallback_active = true;
        }

        host.prepare_frame_for_render(100);
        let committed_frame = host
            .current_frame()
            .ok_or("expected initial fallback frame while unfocused")?;

        assert!(host.set_preview_preset(AmbientPreset::LavaFlow));
        let preview_frame = host
            .current_frame()
            .ok_or("expected preview fallback frame while unfocused")?;
        assert!(!Arc::ptr_eq(&committed_frame, &preview_frame));
        assert_eq!(host.state(), initial);

        assert!(host.clear_preview());
        let restored_frame = host
            .current_frame()
            .ok_or("expected restored fallback frame after clearing preview")?;
        assert!(!Arc::ptr_eq(&preview_frame, &restored_frame));
        assert_eq!(host.effective_preset(), AmbientPreset::AuroraDrift);
        assert_eq!(host.state(), initial);
        Ok(())
    }

    #[test]
    fn ambient_bar_and_popover_separation_invariants_hold() {
        const {
            assert!(AMBIENT_POPOVER_WIDTH_PX > 0.0);
            assert!(ambient_popover_overlay_top_px() > theme::AMBIENT_SLIVER_HEIGHT_PX);
        }
        assert_eq!(
            ambient_popover_overlay_top_px(),
            theme::AMBIENT_SLIVER_HEIGHT_PX + AMBIENT_POPOVER_TOP_GAP_PX
        );
        for preset in AmbientPreset::ALL {
            assert!(
                build_ambient_frame_image(preset, None, 4_200).is_some(),
                "expected valid RenderImage frame for {preset:?}"
            );
        }
    }
}
