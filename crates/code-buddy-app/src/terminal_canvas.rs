use std::collections::HashMap;

use code_buddy_core::{
    ABSENT_ROW_ID, DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG,
    DEFAULT_TERMINAL_FONT_SIZE_PX, DEFAULT_TERMINAL_LINE_HEIGHT_PX, SessionId, SmartCopyTarget,
    TerminalCell, TerminalCellPoint, TerminalCellStyle, TerminalGridGeometry, TerminalMouseButton,
    TerminalMouseSurface, TerminalPalette, TerminalRgb, TerminalSelection, TerminalSelectionMode,
    TerminalSize, TerminalSnapshot, ThemeColors, extract_selected_text, hit_test_terminal_cell,
    is_safe_openable_url, resolve_smart_copy_target,
};
use gpui::{
    App, Bounds, ContentMask, Font, FontFeatures, FontStyle, FontWeight, Hsla, Pixels, Point,
    ShapedLine, SharedString, Size, TextRun, UnderlineStyle, Window, fill, outline, px, rgb,
};

use crate::theme::{
    TERMINAL_CONTEXT_MENU_HEIGHT_PX, TERMINAL_CONTEXT_MENU_MARGIN_PX,
    TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX, TERMINAL_CONTEXT_MENU_SEPARATOR_HEIGHT_PX,
    TERMINAL_CONTEXT_MENU_VERTICAL_PADDING_PX, TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
    TerminalSelectionColors, WCAG_LUMINANCE_OFFSET, contrasting_foreground_for_bg, is_light_rgb,
    linear_to_srgb_channel, relative_luminance, rgb_from_u32, srgb_channel_to_linear,
};

/// Default monospace font family on macOS for terminal cells.
pub const TERMINAL_FONT_FAMILY: &str = "Menlo";
/// Terminal font size in logical pixels (standard crisp Retina terminal size).
pub const TERMINAL_FONT_SIZE_PX: f32 = DEFAULT_TERMINAL_FONT_SIZE_PX as f32;
/// Terminal line height in logical pixels (~1.46x font size for comfortable line spacing).
pub const TERMINAL_LINE_HEIGHT_PX: f32 = DEFAULT_TERMINAL_LINE_HEIGHT_PX;
/// Inner horizontal/vertical padding around the terminal cell grid.
pub const TERMINAL_PADDING_PX: f32 = 10.0;
/// Fallback monospace advance width when CoreText reports zero width.
const FALLBACK_CELL_WIDTH_PX: f32 = 7.8;
/// Minimum terminal grid width in columns.
const MIN_TERMINAL_COLS: u16 = 1;
/// Minimum terminal grid height in rows.
const MIN_TERMINAL_ROWS: u16 = 1;
/// Maximum terminal grid columns clamped against pathological window bounds.
const MAX_TERMINAL_COLS: u16 = 512;
/// Maximum terminal grid rows clamped against pathological window bounds.
const MAX_TERMINAL_ROWS: u16 = 256;
/// Maximum pixel dimension for a single glyph cell when reporting `winsize`.
const MAX_CELL_DIMENSION_PX: f32 = 256.0;
/// Maximum logical canvas pixel dimension passed to `TerminalMouseSurface` (fits comfortably in `u16` / Retina 16K bounds).
const MAX_MOUSE_SURFACE_DIMENSION_PX: f32 = 65_535.0;
/// Alpha opacity of the focused block cursor so the character underneath stays legible.
const FOCUSED_CURSOR_OPACITY: f32 = 0.65;
/// Underline stroke thickness in logical pixels.
const UNDERLINE_THICKNESS_PX: f32 = 1.0;
/// Maximum cached shaped terminal rows retained across frames and Session switches (~8x a 65-row 4K viewport).
pub const MAX_SHAPED_ROW_CACHE_ENTRIES: usize = 512;
/// Minimum WCAG 2.1 AA contrast ratio enforced for ANSI foreground colors painted onto light terminal surfaces.
const LIGHT_SURFACE_MIN_CONTRAST_RATIO: f64 = 4.5;
/// Maximum channel spread (`max - min`) treating an ANSI foreground as achromatic white/gray for clean lightness inversion on light surfaces.
const ACHROMATIC_CHROMA_THRESHOLD: u8 = 24;

/// Resolves the effective terminal surface palette from `snapshot_palette` and the active `theme_colors` (`RULE-027`).
///
/// Replaces unmodified backend defaults (`DEFAULT_TERMINAL_*`) with the active theme's `terminal_bg`,
/// `terminal_fg`, and `terminal_cursor` while preserving explicit OSC 10/11/12 overrides emitted by TUI apps.
pub fn resolve_terminal_surface_palette(
    snapshot_palette: TerminalPalette,
    theme_colors: ThemeColors,
) -> TerminalPalette {
    let default_bg = if snapshot_palette.default_bg == DEFAULT_TERMINAL_BG {
        rgb_from_u32(theme_colors.terminal_bg)
    } else {
        snapshot_palette.default_bg
    };
    let default_fg = if snapshot_palette.default_fg == DEFAULT_TERMINAL_FG {
        rgb_from_u32(theme_colors.terminal_fg)
    } else {
        snapshot_palette.default_fg
    };
    let cursor = match snapshot_palette.cursor {
        Some(c) if c == DEFAULT_TERMINAL_CURSOR => Some(rgb_from_u32(theme_colors.terminal_cursor)),
        None => Some(rgb_from_u32(theme_colors.terminal_cursor)),
        Some(custom) => Some(custom),
    };
    TerminalPalette {
        default_fg,
        default_bg,
        cursor,
    }
}

/// Adjusts an explicit ANSI foreground `fg` so bright dark-theme ANSI colors meet WCAG AA (`>= 4.5:1`) on light terminal surfaces.
///
/// Dark surfaces return `fg` unchanged. On light surfaces (`is_light_rgb(bg)`), already-dark colors
/// pass through untouched, achromatic light grays/white invert cleanly, and bright chromatic colors
/// darken proportionally in linear sRGB while preserving hue.
pub fn resolve_readable_terminal_fg(
    fg: TerminalRgb,
    bg: TerminalRgb,
    default_fg: TerminalRgb,
) -> TerminalRgb {
    if !is_light_rgb(bg) {
        return fg;
    }
    let bg_lum = relative_luminance(bg);
    let max_fg_lum =
        (bg_lum + WCAG_LUMINANCE_OFFSET) / LIGHT_SURFACE_MIN_CONTRAST_RATIO - WCAG_LUMINANCE_OFFSET;
    if max_fg_lum <= 0.0 {
        return default_fg;
    }
    let fg_lum = relative_luminance(fg);
    if fg_lum <= max_fg_lum {
        return fg;
    }
    let max_channel = fg.r.max(fg.g).max(fg.b);
    let min_channel = fg.r.min(fg.g).min(fg.b);
    if max_channel.saturating_sub(min_channel) < ACHROMATIC_CHROMA_THRESHOLD {
        let inverted = TerminalRgb {
            r: u8::MAX - fg.r,
            g: u8::MAX - fg.g,
            b: u8::MAX - fg.b,
        };
        let inv_lum = relative_luminance(inverted);
        if inv_lum <= max_fg_lum {
            return inverted;
        }
        return scale_rgb_linear_to_luminance(inverted, inv_lum, max_fg_lum, default_fg);
    }
    scale_rgb_linear_to_luminance(fg, fg_lum, max_fg_lum, default_fg)
}

/// Darkens `color` proportionally in linear sRGB so its relative luminance does not exceed `target_lum` (`RULE-027`).
fn scale_rgb_linear_to_luminance(
    color: TerminalRgb,
    current_lum: f64,
    target_lum: f64,
    fallback: TerminalRgb,
) -> TerminalRgb {
    if !current_lum.is_finite() || current_lum <= 0.0 {
        return fallback;
    }
    let scale = (target_lum / current_lum).clamp(0.0, 1.0);
    TerminalRgb {
        r: linear_to_srgb_channel(srgb_channel_to_linear(color.r) * scale),
        g: linear_to_srgb_channel(srgb_channel_to_linear(color.g) * scale),
        b: linear_to_srgb_channel(srgb_channel_to_linear(color.b) * scale),
    }
}

/// Resolves `(background_quad, foreground)` colors for one terminal cell across normal and inverse video (`RULE-027`).
///
/// Guarantees readable contrast on light terminal surfaces for both normal cells and inverse-video
/// cells (such as vim/tmux/less status bars emitting `\x1b[7;37m` or `\x1b[7;40m`).
pub fn resolve_cell_colors(
    style: TerminalCellStyle,
    palette: TerminalPalette,
) -> (Option<TerminalRgb>, TerminalRgb) {
    if style.inverse {
        let bg = match (style.fg, style.bg) {
            (Some(explicit_fg), None) => {
                resolve_readable_terminal_fg(explicit_fg, palette.default_bg, palette.default_fg)
            }
            (Some(explicit_fg), Some(_)) => explicit_fg,
            (None, _) => palette.default_fg,
        };
        let fg = match (style.bg, style.fg) {
            (Some(explicit_bg), None) => {
                if is_light_rgb(explicit_bg) == is_light_rgb(bg) {
                    rgb_from_u32(contrasting_foreground_for_bg(bg.to_u32()))
                } else {
                    explicit_bg
                }
            }
            (Some(explicit_bg), Some(_)) => explicit_bg,
            (None, _) => palette.default_bg,
        };
        return (Some(bg), fg);
    }

    let bg = style.bg;
    let fg = match (style.fg, style.bg) {
        (Some(explicit_fg), None) => {
            resolve_readable_terminal_fg(explicit_fg, palette.default_bg, palette.default_fg)
        }
        (Some(explicit_fg), Some(_)) => explicit_fg,
        (None, Some(explicit_bg)) => {
            if is_light_rgb(explicit_bg) == is_light_rgb(palette.default_fg) {
                rgb_from_u32(contrasting_foreground_for_bg(explicit_bg.to_u32()))
            } else {
                palette.default_fg
            }
        }
        (None, None) => palette.default_fg,
    };
    (bg, fg)
}

/// One pre-shaped GPUI `ShapedLine` segment anchored at its starting column on a terminal row.
pub struct CachedShapedSegment {
    /// Starting column index for horizontal placement (`origin_x + cell_width * start_col`).
    pub start_col: usize,
    /// Pre-shaped GPUI `ShapedLine` ready for direct painting without CoreText re-shaping.
    pub line: ShapedLine,
}

/// Cache key uniquely identifying one shaped terminal row under its active selection, palette, and font metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapedRowCacheKey {
    /// Owning Session ID preventing cross-terminal `RowId` collisions while preserving hits across Session switches.
    pub session_id: Option<SessionId>,
    /// Stable `libghostty-vt` row identity (`ABSENT_ROW_ID` bypasses caching).
    pub row_id: [u64; 2],
    /// Per-row content generation bumped whenever cells on this row change.
    pub row_generation: u64,
    /// Inclusive selected column range on this row, if any.
    pub selection_range: Option<(usize, usize)>,
    /// Foreground highlight color applied to `selection_range`, if any.
    pub selection_fg: Option<TerminalRgb>,
    /// Terminal default foreground color affecting unstyled cells.
    pub default_fg: TerminalRgb,
    /// Terminal default background color affecting inverse cells without explicit bg.
    pub default_bg: TerminalRgb,
    /// IEEE-754 bit pattern of measured monospace `cell_width`.
    pub cell_width_bits: u32,
    /// IEEE-754 bit pattern of `font_size`.
    pub font_size_bits: u32,
    /// IEEE-754 bit pattern of `window.scale_factor()` so Retina/non-Retina monitor moves re-shape cleanly.
    pub scale_factor_bits: u32,
}

impl ShapedRowCacheKey {
    /// Returns `true` when this key carries a non-sentinel `RowId` safe for cross-frame reuse.
    pub const fn is_cacheable(self) -> bool {
        self.row_id[0] != ABSENT_ROW_ID[0] || self.row_id[1] != ABSENT_ROW_ID[1]
    }
}

/// Bounded per-`RowId` `ShapedLine` cache eliminating full-viewport CoreText re-shaping on scrolls and idle Buddy ticks.
#[derive(Default)]
pub struct ShapedRowCache {
    entries: HashMap<ShapedRowCacheKey, (u64, Vec<CachedShapedSegment>)>,
    frame_counter: u64,
}

impl ShapedRowCache {
    /// Creates an empty shaped-row cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances the internal frame clock once per painted terminal frame for LRU-style eviction.
    pub fn begin_frame(&mut self) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
    }

    /// Returns the number of currently cached rows.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns cached shaped segments for `key`, or invokes `build` once and caches the result with bounded eviction.
    pub fn get_or_insert_with(
        &mut self,
        key: ShapedRowCacheKey,
        build: impl FnOnce() -> Vec<CachedShapedSegment>,
    ) -> &[CachedShapedSegment] {
        let frame = self.frame_counter;
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_SHAPED_ROW_CACHE_ENTRIES {
                self.evict_stale(frame);
            }
            let segments = build();
            self.entries.insert(key, (frame, segments));
        }
        let Some((last_used, segments)) = self.entries.get_mut(&key) else {
            return &[];
        };
        *last_used = frame;
        segments.as_slice()
    }

    /// Evicts oldest entries strictly older than `current_frame - 1` down to half capacity so active
    /// viewport rows from the previous frame and recent background Sessions survive early-row misses.
    /// Falls back to removing the single oldest entry if all cached entries are from the last two frames.
    fn evict_stale(&mut self, current_frame: u64) {
        let target_len = MAX_SHAPED_ROW_CACHE_ENTRIES / 2;
        let to_remove = self.entries.len().saturating_sub(target_len);
        if to_remove > 0 {
            let mut stale: Vec<(u64, ShapedRowCacheKey)> = self
                .entries
                .iter()
                .filter_map(|(&key, &(last_used, _))| {
                    let age = current_frame.wrapping_sub(last_used);
                    (age > 1).then_some((age, key))
                })
                .collect();
            stale.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
            for (_, key) in stale.into_iter().take(to_remove) {
                self.entries.remove(&key);
            }
        }
        if self.entries.len() >= MAX_SHAPED_ROW_CACHE_ENTRIES
            && let Some(oldest_key) = self
                .entries
                .iter()
                .max_by_key(|(_, (last_used, _))| current_frame.wrapping_sub(*last_used))
                .map(|(key, _)| *key)
        {
            self.entries.remove(&oldest_key);
        }
    }
}

/// Dynamic monospace typography and cell advance metrics passed to `paint_terminal_snapshot`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalCanvasMetrics {
    /// Active terminal font size in logical pixels.
    pub font_size_px: f32,
    /// Active terminal row line height in logical pixels.
    pub line_height_px: f32,
    /// Measured monospace cell advance width in logical pixels.
    pub cell_width: Pixels,
}

/// Cached pixel metrics for painting one terminal frame.
#[derive(Clone, Copy)]
struct GridRenderMetrics {
    /// Left pixel origin of column 0 inside the padded canvas.
    origin_x: Pixels,
    /// Measured monospace cell advance width in pixels.
    cell_width: Pixels,
    /// Fixed row height in pixels.
    line_height: Pixels,
    /// Terminal font size in pixels.
    font_size: Pixels,
}

/// Style key grouping contiguous narrow cells into a single shaped `TextRun`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct TextRunStyleKey {
    /// Resolved foreground color for the run.
    fg: TerminalRgb,
    /// Whether the run uses bold font weight.
    bold: bool,
    /// Whether the run uses italic font style.
    italic: bool,
    /// Whether the run renders a single-line underline.
    underline: bool,
}

/// Converts logical panel bounds and measured font cell geometry into a validated `TerminalSize`.
pub fn compute_terminal_size_from_pixels(
    width_px: f32,
    height_px: f32,
    cell_width_px: f32,
    line_height_px: f32,
) -> TerminalSize {
    let clamped_cell_width = if cell_width_px.is_finite() && cell_width_px >= 1.0 {
        cell_width_px
    } else {
        FALLBACK_CELL_WIDTH_PX
    };
    let clamped_cell_height = if line_height_px.is_finite() && line_height_px >= 1.0 {
        line_height_px
    } else {
        TERMINAL_LINE_HEIGHT_PX
    };

    let usable_width = (width_px - (TERMINAL_PADDING_PX * 2.0)).max(0.0);
    let usable_height = (height_px - (TERMINAL_PADDING_PX * 2.0)).max(0.0);

    let cols = clamp_dimension(
        (usable_width / clamped_cell_width).floor(),
        MIN_TERMINAL_COLS,
        MAX_TERMINAL_COLS,
    );
    let rows = clamp_dimension(
        (usable_height / clamped_cell_height).floor(),
        MIN_TERMINAL_ROWS,
        MAX_TERMINAL_ROWS,
    );

    let cell_width_u32 = clamped_cell_width.round().clamp(1.0, MAX_CELL_DIMENSION_PX) as u32;
    let cell_height_u32 = clamped_cell_height
        .round()
        .clamp(1.0, MAX_CELL_DIMENSION_PX) as u32;

    TerminalSize::new_clamped(cols, rows, cell_width_u32, cell_height_u32)
}

/// Clamps a floating-point grid dimension into `[min, max]`, mapping non-finite values to `min`.
fn clamp_dimension(raw: f32, min: u16, max: u16) -> u16 {
    if !raw.is_finite() || raw < f32::from(min) {
        return min;
    }
    if raw > f32::from(max) {
        return max;
    }
    raw as u16
}

/// Measures the monospace cell advance width for the terminal font at `font_size_px` on the active window.
pub fn measure_cell_width(window: &mut Window, font_size_px: f32) -> Pixels {
    let safe_font_size = if font_size_px.is_finite() && font_size_px >= 1.0 {
        font_size_px
    } else {
        TERMINAL_FONT_SIZE_PX
    };
    let font = terminal_font(false, false);
    let run = TextRun {
        len: 1,
        font,
        color: Hsla::white(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(SharedString::from("M"), px(safe_font_size), &[run], None);
    let measured = f32::from(shaped.width);
    if measured.is_finite() && measured >= 1.0 {
        shaped.width
    } else {
        px((FALLBACK_CELL_WIDTH_PX * (safe_font_size / TERMINAL_FONT_SIZE_PX)).max(1.0))
    }
}

/// Resolved smart-copy payload captured once when the terminal right-click context menu opens.
///
/// Computing target, word, line, and OSC 133 output block on right-click avoids repeating
/// `libghostty-vt` FFI queries on every paint frame and keeps copy payloads stable while PTY output streams.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalContextMenuState {
    /// Window pixel coordinate where the user right-clicked.
    pub position: Point<Pixels>,
    /// Detected native OSC 8 hyperlink, text URL, or POSIX file path under the right-clicked cell.
    pub target: Option<SmartCopyTarget>,
    /// Non-blank word/token under the right-clicked cell.
    pub word: Option<String>,
    /// Full soft-wrapped logical line under the right-clicked cell.
    pub line: Option<String>,
    /// OSC 133 semantic command output block resolved for the right-click (or latest viewport output), or `None` when OSC 133 marks are absent.
    pub output_block: Option<String>,
}

/// Session-scoped terminal selection, pointer gesture, cached canvas geometry, and context-menu state.
///
/// Binding selection and pointer-gesture state to `SessionId` ensures switching, spawning, closing,
/// or dispatching Sessions automatically invalidates prior interactions without manual clears at every switch site.
pub struct TerminalSelectionState {
    canvas_bounds: Option<Bounds<Pixels>>,
    cell_width_px: f32,
    line_height_px: f32,
    selection: Option<(SessionId, TerminalSelection)>,
    drag_anchor: Option<(SessionId, TerminalCellPoint)>,
    drag_mode: TerminalSelectionMode,
    context_menu: Option<(SessionId, TerminalContextMenuState)>,
    reported_button: Option<(SessionId, TerminalMouseButton)>,
    pending_click_cursor: Option<(SessionId, TerminalCellPoint)>,
}

impl TerminalSelectionState {
    /// Creates an empty selection state seeded with a fallback monospace cell width.
    pub const fn new(initial_cell_width_px: f32) -> Self {
        Self {
            canvas_bounds: None,
            cell_width_px: initial_cell_width_px,
            line_height_px: TERMINAL_LINE_HEIGHT_PX,
            selection: None,
            drag_anchor: None,
            drag_mode: TerminalSelectionMode::Character,
            context_menu: None,
            reported_button: None,
            pending_click_cursor: None,
        }
    }

    /// Returns the latest painted terminal canvas bounds, if measured.
    pub const fn canvas_bounds(&self) -> Option<Bounds<Pixels>> {
        self.canvas_bounds
    }

    /// Caches the latest painted terminal canvas bounds, measured monospace cell width, and active line height.
    pub fn update_geometry(
        &mut self,
        bounds: Bounds<Pixels>,
        cell_width_px: f32,
        line_height_px: f32,
    ) {
        self.canvas_bounds = Some(bounds);
        self.cell_width_px = cell_width_px;
        self.line_height_px = if line_height_px.is_finite() && line_height_px >= 1.0 {
            line_height_px
        } else {
            TERMINAL_LINE_HEIGHT_PX
        };
    }

    /// Returns the active selection when it belongs to `active_session_id`.
    pub fn selection_for(&self, active_session_id: Option<SessionId>) -> Option<TerminalSelection> {
        let active_id = active_session_id?;
        self.selection
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, selection)| selection)
    }

    /// Returns the open right-click context menu state when it belongs to `active_session_id`.
    pub fn context_menu_for(
        &self,
        active_session_id: Option<SessionId>,
    ) -> Option<&TerminalContextMenuState> {
        let active_id = active_session_id?;
        self.context_menu
            .as_ref()
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, menu)| menu)
    }

    /// Clears all selection, drag, pointer-gesture, and context-menu state. Returns `true` if any visible state cleared.
    pub fn clear(&mut self) -> bool {
        let had_visible = self.selection.is_some() || self.context_menu.is_some();
        self.selection = None;
        self.drag_anchor = None;
        self.context_menu = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
        had_visible
    }

    /// Dismisses only the floating context menu, returning `true` if one was open.
    pub fn dismiss_context_menu(&mut self) -> bool {
        self.context_menu.take().is_some()
    }

    /// Ends any in-progress mouse drag or TUI button capture and dismisses the context menu (for example on window blur).
    pub fn end_interaction(&mut self) -> bool {
        self.drag_anchor = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
        self.dismiss_context_menu()
    }

    /// Ends any active local drag, pending zero-drag click, or TUI button capture without clearing finalized selection.
    pub fn end_drag(&mut self) {
        self.drag_anchor = None;
        self.reported_button = None;
        self.pending_click_cursor = None;
    }

    /// Returns `true` while a local text-selection drag is in progress.
    pub const fn is_dragging(&self) -> bool {
        self.drag_anchor.is_some()
    }

    /// Returns `true` when `position` lies within the latest painted terminal canvas bounds.
    pub fn contains_point(&self, position: Point<Pixels>) -> bool {
        self.canvas_bounds
            .is_some_and(|bounds| bounds.contains(&position))
    }

    /// Resolves `TerminalMouseSurface`, surface-local pixel coordinates, and clamped cell coordinate for `position`.
    pub fn mouse_surface_and_position(
        &self,
        position: Point<Pixels>,
        snapshot: &TerminalSnapshot,
    ) -> Option<(TerminalMouseSurface, f32, f32, TerminalCellPoint)> {
        let bounds = self.canvas_bounds?;
        let cell = self.hit_test(position, snapshot)?;
        let width_f32 = f32::from(bounds.size.width).max(0.0);
        let height_f32 = f32::from(bounds.size.height).max(0.0);
        let raw_x = f32::from(position.x) - f32::from(bounds.origin.x);
        let raw_y = f32::from(position.y) - f32::from(bounds.origin.y);
        let surface_x_px = if raw_x.is_finite() {
            raw_x.clamp(0.0, width_f32)
        } else {
            0.0
        };
        let surface_y_px = if raw_y.is_finite() {
            raw_y.clamp(0.0, height_f32)
        } else {
            0.0
        };
        let surface = TerminalMouseSurface {
            width_px: clamp_surface_pixel_u32(width_f32),
            height_px: clamp_surface_pixel_u32(height_f32),
            cell_width_px: clamp_surface_pixel_u32(self.cell_width_px),
            cell_height_px: clamp_surface_pixel_u32(self.line_height_px),
            padding_px: TERMINAL_PADDING_PX as u32,
        };
        Some((surface, surface_x_px, surface_y_px, cell))
    }

    /// Records a mouse button press forwarded to a TUI app so drag and release stay paired across Shift changes.
    pub fn begin_reported_button(&mut self, session_id: SessionId, button: TerminalMouseButton) {
        self.selection = None;
        self.drag_anchor = None;
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.reported_button = Some((session_id, button));
    }

    /// Returns the currently held TUI-reported button when it belongs to `active_session_id`.
    pub fn reported_button_for(
        &self,
        active_session_id: Option<SessionId>,
    ) -> Option<TerminalMouseButton> {
        let active_id = active_session_id?;
        self.reported_button
            .filter(|(session_id, _)| *session_id == active_id)
            .map(|(_, button)| button)
    }

    /// Clears and returns `true` when `button` matches the active TUI-reported button for `active_session_id`.
    pub fn take_reported_button_if_matches(
        &mut self,
        active_session_id: Option<SessionId>,
        button: TerminalMouseButton,
    ) -> bool {
        let Some(active_id) = active_session_id else {
            self.reported_button = None;
            return false;
        };
        match self.reported_button {
            Some((session_id, reported)) if session_id == active_id && reported == button => {
                self.reported_button = None;
                true
            }
            Some((session_id, _)) if session_id != active_id => {
                self.reported_button = None;
                false
            }
            _ => false,
        }
    }

    /// Arms a plain zero-drag single click candidate at `cell` for click-to-position cursor on `mouse_up`.
    pub fn arm_click_to_cursor(&mut self, session_id: SessionId, cell: TerminalCellPoint) {
        self.pending_click_cursor = Some((session_id, cell));
    }

    /// Consumes the pending zero-drag click candidate on Left `mouse_up`, returning `Some(cell)` only if released inside the canvas on the same cell.
    pub fn take_click_to_cursor_target(
        &mut self,
        active_session_id: Option<SessionId>,
        position: Point<Pixels>,
        snapshot: Option<&TerminalSnapshot>,
    ) -> Option<TerminalCellPoint> {
        self.drag_anchor = None;
        let (pending_session, down_cell) = self.pending_click_cursor.take()?;
        let active_id = active_session_id?;
        if active_id != pending_session
            || self.selection_for(Some(active_id)).is_some()
            || !self.contains_point(position)
        {
            return None;
        }
        let up_cell = self.hit_test(position, snapshot?)?;
        (up_cell == down_cell).then_some(down_cell)
    }

    /// Opens the right-click context menu for `session_id` with captured smart-copy context without clearing selection.
    pub fn open_context_menu(&mut self, session_id: SessionId, menu: TerminalContextMenuState) {
        self.drag_anchor = None;
        self.pending_click_cursor = None;
        self.context_menu = Some((session_id, menu));
    }

    /// Takes and dismisses the open right-click context menu state without cloning its payloads.
    pub fn take_context_menu(&mut self) -> Option<TerminalContextMenuState> {
        self.context_menu.take().map(|(_, menu)| menu)
    }

    /// Selects all visible rows in `snapshot` for `session_id` (`Cmd+A`).
    pub fn select_all(&mut self, session_id: SessionId, snapshot: &TerminalSnapshot) {
        self.drag_anchor = None;
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.selection =
            TerminalSelection::select_all(snapshot).map(|selection| (session_id, selection));
    }

    /// Hit-tests window `position` against cached terminal canvas bounds and `snapshot` dimensions.
    pub fn hit_test(
        &self,
        position: Point<Pixels>,
        snapshot: &TerminalSnapshot,
    ) -> Option<TerminalCellPoint> {
        let bounds = self.canvas_bounds?;
        hit_test_terminal_cell(
            f32::from(position.x),
            f32::from(position.y),
            TerminalGridGeometry {
                bounds_origin_x: f32::from(bounds.origin.x),
                bounds_origin_y: f32::from(bounds.origin.y),
                padding_px: TERMINAL_PADDING_PX,
                cell_width_px: self.cell_width_px,
                line_height_px: self.line_height_px,
                cols: snapshot.cols,
                rows: snapshot.rows,
            },
        )
    }

    /// Handles left `mouse_down` on the terminal canvas (single click, double-click word, triple-click line, Shift+click).
    pub fn handle_left_mouse_down(
        &mut self,
        session_id: SessionId,
        cell: TerminalCellPoint,
        click_count: usize,
        shift: bool,
    ) {
        self.context_menu = None;
        self.pending_click_cursor = None;
        self.reported_button = None;
        if shift && let Some(existing) = self.selection_for(Some(session_id)) {
            self.selection = Some((session_id, existing.extend_to(cell)));
            self.drag_anchor = Some((session_id, existing.anchor));
            self.drag_mode = existing.mode;
            return;
        }

        match click_count {
            0 | 1 => {
                self.selection = None;
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Character;
            }
            2 => {
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Word;
                self.selection = Some((
                    session_id,
                    TerminalSelection::new(cell, cell, TerminalSelectionMode::Word),
                ));
            }
            _ => {
                self.drag_anchor = Some((session_id, cell));
                self.drag_mode = TerminalSelectionMode::Line;
                self.selection = Some((
                    session_id,
                    TerminalSelection::new(cell, cell, TerminalSelectionMode::Line),
                ));
            }
        }
    }

    /// Updates an active mouse drag and returns `true` only when the highlighted selection changed.
    pub fn handle_mouse_drag(
        &mut self,
        active_session_id: Option<SessionId>,
        position: Point<Pixels>,
        is_dragging: bool,
        snapshot: Option<&TerminalSnapshot>,
    ) -> bool {
        let Some((drag_session_id, anchor)) = self.drag_anchor else {
            return false;
        };
        if !is_dragging || active_session_id != Some(drag_session_id) {
            self.drag_anchor = None;
            self.pending_click_cursor = None;
            return false;
        }
        let Some(snapshot) = snapshot else {
            return false;
        };
        let Some(cell) = self.hit_test(position, snapshot) else {
            return false;
        };

        let existing = self.selection_for(Some(drag_session_id));
        let next_selection = match self.drag_mode {
            TerminalSelectionMode::Character => {
                if cell != anchor || existing.is_some() {
                    self.pending_click_cursor = None;
                    Some((
                        drag_session_id,
                        TerminalSelection::new(anchor, cell, TerminalSelectionMode::Character),
                    ))
                } else {
                    None
                }
            }
            mode => {
                self.pending_click_cursor = None;
                Some((drag_session_id, TerminalSelection::new(anchor, cell, mode)))
            }
        };

        if next_selection != self.selection {
            self.selection = next_selection;
            true
        } else {
            false
        }
    }
}

/// Extracts non-empty copyable text for `Cmd+C` / right-click Copy from the active selection only.
///
/// Returns `None` when nothing is selected or the selected cells contain only whitespace,
/// matching standard macOS terminal behavior.
pub fn resolve_selected_copy_text(
    snapshot: Option<&TerminalSnapshot>,
    selection: Option<TerminalSelection>,
) -> Option<String> {
    let snapshot = snapshot?;
    let selection = selection?;
    let text = extract_selected_text(snapshot, &selection);
    if text.is_empty() { None } else { Some(text) }
}

/// Resolves copyable text for `Cmd+Shift+C`: prefers an active non-empty selection without querying
/// the terminal engine, falling back to `load_visible_text` when nothing is selected.
pub fn resolve_cmd_shift_c_copy_text<E>(
    snapshot: Option<&TerminalSnapshot>,
    selection: Option<TerminalSelection>,
    load_visible_text: impl FnOnce() -> Result<Option<String>, E>,
) -> Result<Option<String>, E> {
    if let Some(selected) = resolve_selected_copy_text(snapshot, selection) {
        return Ok(Some(selected));
    }
    Ok(load_visible_text()?.filter(|text| !text.is_empty()))
}

/// Resolves a safe browser-openable `http(s)://` URL under `cell` for `Cmd+Click`, preferring
/// native OSC 8 hyperlinks and blocking non-HTTP(S) schemes such as `file://` or `javascript:`.
pub fn resolve_cmd_click_open_url(
    snapshot: &TerminalSnapshot,
    cell: TerminalCellPoint,
    osc8_hyperlink: Option<&str>,
) -> Option<String> {
    match resolve_smart_copy_target(snapshot, cell, osc8_hyperlink) {
        Some(SmartCopyTarget::Url(url)) if is_safe_openable_url(&url) => Some(url),
        _ => None,
    }
}

/// Estimates the logical pixel height of a floating terminal context menu with `item_count` rows
/// and `separator_count` horizontal dividers for viewport edge clamping.
pub fn estimate_terminal_context_menu_height(item_count: usize, separator_count: usize) -> f32 {
    TERMINAL_CONTEXT_MENU_VERTICAL_PADDING_PX
        + (item_count as f32) * TERMINAL_CONTEXT_MENU_ROW_HEIGHT_PX
        + (separator_count as f32) * TERMINAL_CONTEXT_MENU_SEPARATOR_HEIGHT_PX
}

/// Clamps a floating context menu origin with `menu_width` and `menu_height` inside the active window viewport (`RULE-027`).
pub fn clamp_menu_origin(
    click_x: f32,
    click_y: f32,
    menu_width: f32,
    menu_height: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let safe_width = if menu_width.is_finite() && menu_width > 0.0 {
        menu_width
    } else {
        TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX
    };
    let safe_height = if menu_height.is_finite() && menu_height > 0.0 {
        menu_height
    } else {
        TERMINAL_CONTEXT_MENU_HEIGHT_PX
    };
    let max_x = (viewport_width - safe_width - TERMINAL_CONTEXT_MENU_MARGIN_PX)
        .max(TERMINAL_CONTEXT_MENU_MARGIN_PX);
    let max_y = (viewport_height - safe_height - TERMINAL_CONTEXT_MENU_MARGIN_PX)
        .max(TERMINAL_CONTEXT_MENU_MARGIN_PX);
    let clamped_x = if click_x.is_finite() {
        click_x.clamp(TERMINAL_CONTEXT_MENU_MARGIN_PX, max_x)
    } else {
        TERMINAL_CONTEXT_MENU_MARGIN_PX
    };
    let clamped_y = if click_y.is_finite() {
        click_y.clamp(TERMINAL_CONTEXT_MENU_MARGIN_PX, max_y)
    } else {
        TERMINAL_CONTEXT_MENU_MARGIN_PX
    };
    (clamped_x, clamped_y)
}

/// Paints a `TerminalSnapshot` directly onto the GPUI Metal scene graph inside a strict clip mask,
/// reusing per-`RowId` `ShapedLine` segments from `shaped_cache` and skipping unstyled row backgrounds in O(1).
#[allow(clippy::too_many_arguments)]
pub fn paint_terminal_snapshot(
    bounds: Bounds<Pixels>,
    session_id: Option<SessionId>,
    snapshot: &TerminalSnapshot,
    theme_colors: ThemeColors,
    canvas_metrics: TerminalCanvasMetrics,
    is_focused: bool,
    selection: Option<(TerminalSelection, TerminalSelectionColors)>,
    shaped_cache: &mut ShapedRowCache,
    window: &mut Window,
    cx: &mut App,
) {
    shaped_cache.begin_frame();
    let effective_palette = resolve_terminal_surface_palette(snapshot.palette, theme_colors);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let default_bg = to_hsla(effective_palette.default_bg);
        let default_fg = to_hsla(effective_palette.default_fg);
        let cursor_color = effective_palette.cursor.map_or(default_fg, to_hsla);

        window.paint_quad(fill(bounds, default_bg));

        let safe_font_size_px =
            if canvas_metrics.font_size_px.is_finite() && canvas_metrics.font_size_px >= 1.0 {
                canvas_metrics.font_size_px
            } else {
                TERMINAL_FONT_SIZE_PX
            };
        let safe_line_height_px =
            if canvas_metrics.line_height_px.is_finite() && canvas_metrics.line_height_px >= 1.0 {
                canvas_metrics.line_height_px
            } else {
                TERMINAL_LINE_HEIGHT_PX
            };
        let metrics = GridRenderMetrics {
            origin_x: bounds.origin.x + px(TERMINAL_PADDING_PX),
            cell_width: canvas_metrics.cell_width,
            line_height: px(safe_line_height_px),
            font_size: px(safe_font_size_px),
        };
        let origin_y = bounds.origin.y + px(TERMINAL_PADDING_PX);
        let cell_width_bits = f32::from(metrics.cell_width).to_bits();
        let font_size_bits = f32::from(metrics.font_size).to_bits();
        let scale_factor_bits = window.scale_factor().to_bits();
        // Resolve selection bounds once per frame so Word/Line boundary scans never repeat per row.
        let resolved_selection = selection.and_then(|(active, colors)| {
            active
                .normalized_bounds(snapshot)
                .map(|bounds_pair| (bounds_pair, colors))
        });

        for row_index in 0..snapshot.row_count() {
            let row_y = origin_y + metrics.line_height * (row_index as f32);
            if row_y >= bounds.origin.y + bounds.size.height {
                break;
            }
            let Some(row_cells) = snapshot.row_cells(row_index) else {
                continue;
            };
            let Some(row_meta) = snapshot.row_meta(row_index) else {
                continue;
            };
            let row_selection = resolved_selection.and_then(|((start, end), colors)| {
                TerminalSelection::row_col_range_for_bounds(snapshot, start, end, row_index)
                    .map(|cols| (cols, colors))
            });
            if row_meta.has_bg_or_inverse || row_selection.is_some() {
                paint_row_backgrounds(
                    row_cells,
                    row_y,
                    metrics,
                    effective_palette,
                    row_selection,
                    window,
                );
            }

            let cache_key = ShapedRowCacheKey {
                session_id,
                row_id: row_meta.row_id,
                row_generation: row_meta.row_generation,
                selection_range: row_selection.map(|(cols, _)| cols),
                selection_fg: row_selection.map(|(_, colors)| colors.foreground),
                default_fg: effective_palette.default_fg,
                default_bg: effective_palette.default_bg,
                cell_width_bits,
                font_size_bits,
                scale_factor_bits,
            };
            if cache_key.is_cacheable() {
                let segments = shaped_cache.get_or_insert_with(cache_key, || {
                    shape_row_segments(
                        row_cells,
                        metrics,
                        snapshot,
                        effective_palette,
                        row_selection,
                        window,
                    )
                });
                paint_cached_segments(segments, row_y, metrics, window, cx);
            } else {
                let segments = shape_row_segments(
                    row_cells,
                    metrics,
                    snapshot,
                    effective_palette,
                    row_selection,
                    window,
                );
                paint_cached_segments(&segments, row_y, metrics, window, cx);
            }
        }

        if snapshot.cursor.visible
            && snapshot.cursor.row < snapshot.rows
            && snapshot.cursor.col < snapshot.cols
        {
            let cursor_origin = Point::new(
                metrics.origin_x + metrics.cell_width * f32::from(snapshot.cursor.col),
                origin_y + metrics.line_height * f32::from(snapshot.cursor.row),
            );
            let cursor_bounds = Bounds::new(
                cursor_origin,
                Size::new(metrics.cell_width, metrics.line_height),
            );
            if is_focused {
                let mut translucent_cursor = cursor_color;
                translucent_cursor.a = FOCUSED_CURSOR_OPACITY;
                window.paint_quad(fill(cursor_bounds, translucent_cursor));
            } else {
                window.paint_quad(outline(
                    cursor_bounds,
                    cursor_color,
                    gpui::BorderStyle::Solid,
                ));
            }
        }
    });
}

/// Coalesces adjacent cells sharing a resolved background or selection highlight color into minimal GPU quads.
fn paint_row_backgrounds(
    row_cells: &[TerminalCell],
    row_y: Pixels,
    metrics: GridRenderMetrics,
    palette: TerminalPalette,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    window: &mut Window,
) {
    let mut run_start_col: Option<usize> = None;
    let mut run_bg: Option<TerminalRgb> = None;

    for (col_index, cell) in row_cells.iter().enumerate() {
        let selected_bg = row_selection.and_then(|((start, end), colors)| {
            (col_index >= start && col_index <= end).then_some(colors.background)
        });
        let resolved_bg = if let Some(bg) = selected_bg {
            Some(bg)
        } else {
            resolve_cell_colors(cell.style, palette).0
        };

        if resolved_bg != run_bg {
            if let (Some(start), Some(bg_rgb)) = (run_start_col, run_bg) {
                paint_bg_span(start, col_index, bg_rgb, row_y, metrics, window);
            }
            run_start_col = resolved_bg.map(|_| col_index);
            run_bg = resolved_bg;
        }
    }

    if let (Some(start), Some(bg_rgb)) = (run_start_col, run_bg) {
        paint_bg_span(start, row_cells.len(), bg_rgb, row_y, metrics, window);
    }
}

/// Paints a solid background quad covering columns `start_col..end_col` on `row_y`.
fn paint_bg_span(
    start_col: usize,
    end_col: usize,
    bg_rgb: TerminalRgb,
    row_y: Pixels,
    metrics: GridRenderMetrics,
    window: &mut Window,
) {
    // Clamp against accidental inverted bounds so we never paint a negative-width quad.
    let span_cols = end_col.saturating_sub(start_col);
    if span_cols == 0 {
        return;
    }
    let quad_bounds = Bounds::new(
        Point::new(
            metrics.origin_x + metrics.cell_width * (start_col as f32),
            row_y,
        ),
        Size::new(metrics.cell_width * (span_cols as f32), metrics.line_height),
    );
    window.paint_quad(fill(quad_bounds, to_hsla(bg_rgb)));
}

/// Paints pre-shaped `CachedShapedSegment`s onto `row_y` without touching row cells or CoreText shaping.
fn paint_cached_segments(
    segments: &[CachedShapedSegment],
    row_y: Pixels,
    metrics: GridRenderMetrics,
    window: &mut Window,
    cx: &mut App,
) {
    for segment in segments {
        let origin = Point::new(
            metrics.origin_x + metrics.cell_width * (segment.start_col as f32),
            row_y,
        );
        if let Err(err) = segment.line.paint(origin, metrics.line_height, window, cx) {
            eprintln!("code-buddy failed to paint terminal row: {err}");
        }
    }
}

/// Shapes one terminal row's glyphs into cacheable `CachedShapedSegment`s, isolating wide/complex clusters for column alignment.
fn shape_row_segments(
    row_cells: &[TerminalCell],
    metrics: GridRenderMetrics,
    snapshot: &TerminalSnapshot,
    palette: TerminalPalette,
    row_selection: Option<((usize, usize), TerminalSelectionColors)>,
    window: &mut Window,
) -> Vec<CachedShapedSegment> {
    let mut segments: Vec<CachedShapedSegment> = Vec::new();
    let mut segment_start_col: Option<usize> = None;
    let mut segment_text = String::new();
    let mut segment_runs: Vec<TextRun> = Vec::new();
    let mut current_key: Option<TextRunStyleKey> = None;
    let mut segment_has_underline = false;
    let mut inline_buf = [0u8; 4];

    for (col_index, cell) in row_cells.iter().enumerate() {
        if cell.display_width == 0 {
            continue;
        }

        let selected_fg = row_selection.and_then(|((start, end), colors)| {
            (col_index >= start && col_index <= end).then_some(colors.foreground)
        });
        let fg = if let Some(fg) = selected_fg {
            fg
        } else {
            resolve_cell_colors(cell.style, palette).1
        };
        let key = TextRunStyleKey {
            fg,
            bold: cell.style.bold,
            italic: cell.style.italic,
            underline: cell.style.underline,
        };
        let glyph = if cell.style.invisible || cell.glyph.is_empty() {
            " "
        } else {
            let resolved = snapshot.cell_text(cell, &mut inline_buf);
            if resolved.is_empty() { " " } else { resolved }
        };

        // Paint wide CJK/emoji cells or multi-scalar grapheme clusters individually at their exact
        // column x-offset so GPUI's monospace `force_width` never shifts subsequent columns left.
        let is_complex_cell =
            cell.display_width > 1 || (!cell.style.invisible && cell.glyph.is_grapheme_cluster());
        if is_complex_cell {
            flush_narrow_segment(
                &mut segment_start_col,
                &mut segment_text,
                &mut segment_runs,
                &mut current_key,
                &mut segment_has_underline,
                metrics,
                window,
                &mut segments,
            );
            let run = make_text_run(glyph.len(), key);
            let shaped = window.text_system().shape_line(
                SharedString::from(glyph.to_string()),
                metrics.font_size,
                &[run],
                None,
            );
            segments.push(CachedShapedSegment {
                start_col: col_index,
                line: shaped,
            });
            continue;
        }

        if segment_start_col.is_none() {
            segment_start_col = Some(col_index);
        }
        segment_text.push_str(glyph);
        if key.underline {
            segment_has_underline = true;
        }
        if current_key == Some(key)
            && let Some(last_run) = segment_runs.last_mut()
        {
            last_run.len += glyph.len();
        } else {
            segment_runs.push(make_text_run(glyph.len(), key));
            current_key = Some(key);
        }
    }

    flush_narrow_segment(
        &mut segment_start_col,
        &mut segment_text,
        &mut segment_runs,
        &mut current_key,
        &mut segment_has_underline,
        metrics,
        window,
        &mut segments,
    );
    segments
}

/// Shapes the accumulated narrow-cell text buffer into `out_segments`, then resets scratch buffers.
#[allow(clippy::too_many_arguments)]
fn flush_narrow_segment(
    segment_start_col: &mut Option<usize>,
    segment_text: &mut String,
    segment_runs: &mut Vec<TextRun>,
    current_key: &mut Option<TextRunStyleKey>,
    segment_has_underline: &mut bool,
    metrics: GridRenderMetrics,
    window: &mut Window,
    out_segments: &mut Vec<CachedShapedSegment>,
) {
    if let Some(start_col) = segment_start_col.take()
        && (!segment_text.trim().is_empty() || *segment_has_underline)
    {
        let text = std::mem::take(segment_text);
        let shaped = window.text_system().shape_line(
            SharedString::from(text),
            metrics.font_size,
            segment_runs,
            Some(metrics.cell_width),
        );
        out_segments.push(CachedShapedSegment {
            start_col,
            line: shaped,
        });
    }
    segment_text.clear();
    segment_runs.clear();
    *current_key = None;
    *segment_has_underline = false;
}

/// Builds a GPUI `TextRun` of `byte_len` bytes from a resolved `TextRunStyleKey`.
fn make_text_run(byte_len: usize, key: TextRunStyleKey) -> TextRun {
    let color = to_hsla(key.fg);
    let underline = key.underline.then(|| UnderlineStyle {
        color: Some(color),
        thickness: px(UNDERLINE_THICKNESS_PX),
        wavy: false,
    });
    TextRun {
        len: byte_len,
        font: terminal_font(key.bold, key.italic),
        color,
        background_color: None,
        underline,
        strikethrough: None,
    }
}

/// Constructs the monospace terminal `Font` for the requested bold/italic flags.
fn terminal_font(bold: bool, italic: bool) -> Font {
    Font {
        family: SharedString::from(TERMINAL_FONT_FAMILY),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

/// Clamps a positive logical pixel dimension into `[1, MAX_MOUSE_SURFACE_DIMENSION_PX]`.
fn clamp_surface_pixel_u32(raw: f32) -> u32 {
    if !raw.is_finite() || raw <= 1.0 {
        return 1;
    }
    raw.round().clamp(1.0, MAX_MOUSE_SURFACE_DIMENSION_PX) as u32
}

/// Converts a core `TerminalRgb` into GPUI `Hsla`.
fn to_hsla(color: TerminalRgb) -> Hsla {
    rgb(color.to_u32()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_terminal_size_clamps_both_lower_and_upper_bounds() {
        let tiny = compute_terminal_size_from_pixels(0.0, 0.0, 8.0, 16.0);
        assert_eq!(tiny.cols(), 1);
        assert_eq!(tiny.rows(), 1);

        let nan_bounds = compute_terminal_size_from_pixels(f32::NAN, -50.0, 0.0, -4.0);
        assert_eq!(nan_bounds.cols(), 1);
        assert_eq!(nan_bounds.rows(), 1);

        let huge = compute_terminal_size_from_pixels(100_000.0, 100_000.0, 8.0, 16.0);
        assert_eq!(huge.cols(), MAX_TERMINAL_COLS);
        assert_eq!(huge.rows(), MAX_TERMINAL_ROWS);

        let standard = compute_terminal_size_from_pixels(820.0, 500.0, 8.0, 16.0);
        assert_eq!(standard.cols(), 100);
        assert_eq!(standard.rows(), 30);
        assert_eq!(standard.cell_width_px(), 8);
        assert_eq!(standard.cell_height_px(), 16);
    }

    fn sample_snapshot() -> TerminalSnapshot {
        use code_buddy_core::{
            TerminalCell, TerminalCellStyle, TerminalCursor, TerminalPalette, TerminalRowMeta,
        };
        let rows_text = ["hello world", "second line", ""];
        let mut cells = Vec::with_capacity(rows_text.len() * 12);
        for text in rows_text {
            let mut count = 0usize;
            for ch in text.chars() {
                cells.push(TerminalCell::from_char(ch, TerminalCellStyle::default(), 1));
                count += 1;
            }
            while count < 12 {
                cells.push(TerminalCell::blank());
                count += 1;
            }
        }
        TerminalSnapshot {
            cols: 12,
            rows: 3,
            cells,
            row_meta: vec![TerminalRowMeta::default(); 3],
            graphemes: Vec::new(),
            cursor: TerminalCursor {
                col: 0,
                row: 0,
                visible: true,
            },
            palette: TerminalPalette::default(),
        }
    }

    #[test]
    fn shaped_row_cache_reuses_unchanged_rows_across_scrolls_invalidates_on_changes_and_bounds_size()
     {
        let mut cache = ShapedRowCache::new();
        let make_key = |row_id: [u64; 2], row_generation: u64| ShapedRowCacheKey {
            session_id: Some(SessionId::new(1)),
            row_id,
            row_generation,
            selection_range: None,
            selection_fg: None,
            default_fg: code_buddy_core::DEFAULT_TERMINAL_FG,
            default_bg: code_buddy_core::DEFAULT_TERMINAL_BG,
            cell_width_bits: 7.8f32.to_bits(),
            font_size_bits: TERMINAL_FONT_SIZE_PX.to_bits(),
            scale_factor_bits: 2.0f32.to_bits(),
        };

        assert!(!make_key(ABSENT_ROW_ID, 1).is_cacheable());
        assert!(make_key([1, 42], 1).is_cacheable());

        cache.begin_frame();
        let mut shaped_count = 0usize;
        for id in 1u64..=50 {
            let _ = cache.get_or_insert_with(make_key([1, id], 1), || {
                shaped_count += 1;
                vec![CachedShapedSegment {
                    start_col: 0,
                    line: ShapedLine::default(),
                }]
            });
        }
        assert_eq!(shaped_count, 50);
        assert_eq!(cache.len(), 50);

        cache.begin_frame();
        for id in 1u64..=50 {
            let _ = cache.get_or_insert_with(make_key([1, id], 1), || {
                shaped_count += 1;
                Vec::new()
            });
        }
        assert_eq!(shaped_count, 50);

        cache.begin_frame();
        for id in 2u64..=51 {
            let _ = cache.get_or_insert_with(make_key([1, id], 1), || {
                shaped_count += 1;
                Vec::new()
            });
        }
        assert_eq!(shaped_count, 51);

        let _ = cache.get_or_insert_with(make_key([1, 51], 2), || {
            shaped_count += 1;
            Vec::new()
        });
        let mut selected_key = make_key([1, 51], 2);
        selected_key.selection_range = Some((0, 5));
        let _ = cache.get_or_insert_with(selected_key, || {
            shaped_count += 1;
            Vec::new()
        });
        assert_eq!(shaped_count, 53);

        cache.begin_frame();
        for id in 1_000u64..(1_000 + MAX_SHAPED_ROW_CACHE_ENTRIES as u64 + 64) {
            let _ = cache.get_or_insert_with(make_key([2, id], 1), Vec::new);
        }
        assert!(cache.len() <= MAX_SHAPED_ROW_CACHE_ENTRIES);
    }

    #[test]
    fn shaped_row_cache_row_zero_miss_at_capacity_preserves_previous_frame_viewport() {
        let mut cache = ShapedRowCache::new();
        let make_key = |session: u64, row_id: u64| ShapedRowCacheKey {
            session_id: Some(SessionId::new(session)),
            row_id: [session, row_id],
            row_generation: 1,
            selection_range: None,
            selection_fg: None,
            default_fg: code_buddy_core::DEFAULT_TERMINAL_FG,
            default_bg: code_buddy_core::DEFAULT_TERMINAL_BG,
            cell_width_bits: 7.8f32.to_bits(),
            font_size_bits: TERMINAL_FONT_SIZE_PX.to_bits(),
            scale_factor_bits: 2.0f32.to_bits(),
        };

        let viewport_rows = 65u64;
        let stale_rows = (MAX_SHAPED_ROW_CACHE_ENTRIES as u64) - viewport_rows;
        cache.begin_frame();
        for id in 1..=stale_rows {
            let _ = cache.get_or_insert_with(make_key(99, id), Vec::new);
        }

        cache.begin_frame();
        cache.begin_frame();
        for id in 1..=viewport_rows {
            let _ = cache.get_or_insert_with(make_key(1, id), Vec::new);
        }
        assert_eq!(cache.len(), MAX_SHAPED_ROW_CACHE_ENTRIES);

        cache.begin_frame();
        let mut miss_count = 0usize;
        let _ = cache.get_or_insert_with(make_key(1, 0), || {
            miss_count += 1;
            Vec::new()
        });
        for id in 1..viewport_rows {
            let _ = cache.get_or_insert_with(make_key(1, id), || {
                miss_count += 1;
                Vec::new()
            });
        }
        assert_eq!(
            miss_count, 1,
            "a row-0 miss at capacity must keep all previous-frame viewport rows cached"
        );
        assert!(cache.len() <= MAX_SHAPED_ROW_CACHE_ENTRIES);
    }

    #[test]
    fn cmd_c_copies_only_active_selection_and_cmd_a_selects_full_viewport() {
        let snapshot = sample_snapshot();

        assert_eq!(resolve_selected_copy_text(Some(&snapshot), None), None);

        let blank_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 2 },
            TerminalCellPoint { col: 5, row: 2 },
            TerminalSelectionMode::Character,
        );
        assert_eq!(
            resolve_selected_copy_text(Some(&snapshot), Some(blank_sel)),
            None
        );

        let select_all = TerminalSelection::select_all(&snapshot);
        assert_eq!(
            resolve_selected_copy_text(Some(&snapshot), select_all).as_deref(),
            Some("hello world\nsecond line")
        );
    }

    #[test]
    fn selection_state_auto_invalidates_across_session_switches() {
        let snapshot = sample_snapshot();
        let session_a = SessionId::new(1);
        let session_b = SessionId::new(2);
        let mut state = TerminalSelectionState::new(8.0);

        state.select_all(session_a, &snapshot);
        state.open_context_menu(
            session_a,
            TerminalContextMenuState {
                position: Point::new(px(40.0), px(40.0)),
                target: None,
                word: Some("hello".to_string()),
                line: Some("hello world".to_string()),
                output_block: None,
            },
        );
        assert!(state.selection_for(Some(session_a)).is_some());
        assert!(state.context_menu_for(Some(session_a)).is_some());

        assert_eq!(state.selection_for(Some(session_b)), None);
        assert_eq!(state.context_menu_for(Some(session_b)), None);
        assert_eq!(state.selection_for(None), None);
    }

    #[test]
    fn clamp_context_menu_origin_keeps_menu_inside_window_bounds() {
        let width = crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX;
        let (x, y) = clamp_menu_origin(
            1300.0,
            840.0,
            width,
            TERMINAL_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x, 1360.0 - width - TERMINAL_CONTEXT_MENU_MARGIN_PX);
        assert_eq!(
            y,
            860.0 - TERMINAL_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );

        let (nan_x, nan_y) = clamp_menu_origin(
            f32::NAN,
            -20.0,
            width,
            TERMINAL_CONTEXT_MENU_HEIGHT_PX,
            800.0,
            600.0,
        );
        assert_eq!(nan_x, TERMINAL_CONTEXT_MENU_MARGIN_PX);
        assert_eq!(nan_y, TERMINAL_CONTEXT_MENU_MARGIN_PX);
    }

    #[test]
    fn clamp_menu_origin_respects_custom_menu_height_for_sidebar_context_menu() {
        let max_y =
            860.0 - crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX;
        let (x_at_boundary, y_at_boundary) = clamp_menu_origin(
            240.0,
            max_y,
            crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_at_boundary, 240.0);
        assert_eq!(y_at_boundary, max_y);

        let (x_past_boundary, y_past_boundary) = clamp_menu_origin(
            240.0,
            max_y + 1.0,
            crate::theme::TERMINAL_CONTEXT_MENU_WIDTH_PX,
            crate::theme::SIDEBAR_CONTEXT_MENU_HEIGHT_PX,
            1360.0,
            860.0,
        );
        assert_eq!(x_past_boundary, 240.0);
        assert_eq!(y_past_boundary, max_y);
    }

    #[test]
    fn mouse_gesture_state_distinguishes_zero_drag_click_from_drag_and_tracks_reported_buttons() {
        use code_buddy_core::TerminalMouseButton;

        let snapshot = sample_snapshot();
        let session_a = SessionId::new(1);
        let session_b = SessionId::new(2);
        let mut state = TerminalSelectionState::new(8.0);
        let bounds = Bounds::new(
            Point::new(px(100.0), px(50.0)),
            Size::new(px(120.0), px(80.0)),
        );
        state.update_geometry(bounds, 8.0, TERMINAL_LINE_HEIGHT_PX);

        let cell_2_0_pos = Point::new(
            px(100.0 + TERMINAL_PADDING_PX + 18.0),
            px(50.0 + TERMINAL_PADDING_PX + 4.0),
        );
        let cell_4_0_pos = Point::new(
            px(100.0 + TERMINAL_PADDING_PX + 34.0),
            px(50.0 + TERMINAL_PADDING_PX + 4.0),
        );
        assert!(state.contains_point(cell_2_0_pos));
        assert!(!state.contains_point(Point::new(px(20.0), px(20.0))));

        let surface_hit = state.mouse_surface_and_position(cell_2_0_pos, &snapshot);
        assert!(surface_hit.is_some());
        if let Some((surface, sx, sy, cell)) = surface_hit {
            assert_eq!(surface.width_px, 120);
            assert_eq!(surface.height_px, 80);
            assert_eq!(surface.padding_px, TERMINAL_PADDING_PX as u32);
            assert_eq!(cell, TerminalCellPoint { col: 2, row: 0 });
            assert!((sx - 28.0).abs() < 0.01);
            assert!((sy - 14.0).abs() < 0.01);
        }

        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 2, row: 0 }, 1, false);
        state.arm_click_to_cursor(session_a, TerminalCellPoint { col: 2, row: 0 });
        assert_eq!(
            state.take_click_to_cursor_target(Some(session_a), cell_2_0_pos, Some(&snapshot)),
            Some(TerminalCellPoint { col: 2, row: 0 })
        );

        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 2, row: 0 }, 1, false);
        state.arm_click_to_cursor(session_a, TerminalCellPoint { col: 2, row: 0 });
        assert!(state.handle_mouse_drag(Some(session_a), cell_4_0_pos, true, Some(&snapshot)));
        assert!(state.handle_mouse_drag(Some(session_a), cell_2_0_pos, true, Some(&snapshot)));
        assert_eq!(
            state.take_click_to_cursor_target(Some(session_a), cell_2_0_pos, Some(&snapshot)),
            None
        );

        state.begin_reported_button(session_a, TerminalMouseButton::Right);
        assert_eq!(
            state.reported_button_for(Some(session_a)),
            Some(TerminalMouseButton::Right)
        );
        assert_eq!(state.reported_button_for(Some(session_b)), None);
        assert!(!state.take_reported_button_if_matches(Some(session_a), TerminalMouseButton::Left));
        assert!(state.take_reported_button_if_matches(Some(session_a), TerminalMouseButton::Right));
        assert_eq!(state.reported_button_for(Some(session_a)), None);

        let origin_cell = TerminalCellPoint { col: 0, row: 0 };
        state.handle_left_mouse_down(session_a, origin_cell, 1, false);
        state.arm_click_to_cursor(session_a, origin_cell);
        assert_eq!(
            state.take_click_to_cursor_target(
                Some(session_a),
                Point::new(px(10.0), px(10.0)),
                Some(&snapshot)
            ),
            None
        );

        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 0, row: 0 }, 2, false);
        assert!(state.selection_for(Some(session_a)).is_some());
        state.handle_left_mouse_down(session_a, TerminalCellPoint { col: 6, row: 0 }, 2, false);
        assert_eq!(
            state.selection_for(Some(session_a)),
            Some(TerminalSelection::new(
                TerminalCellPoint { col: 6, row: 0 },
                TerminalCellPoint { col: 6, row: 0 },
                TerminalSelectionMode::Word,
            ))
        );
    }

    #[test]
    fn selection_geometry_hit_tests_and_reports_surface_with_zoomed_line_height() {
        let snapshot = sample_snapshot();
        let mut state = TerminalSelectionState::new(12.0);
        let bounds = Bounds::new(
            Point::new(px(40.0), px(20.0)),
            Size::new(px(300.0), px(200.0)),
        );
        let zoomed_cell_width = 12.0;
        let zoomed_line_height = 29.0;
        state.update_geometry(bounds, zoomed_cell_width, zoomed_line_height);
        assert_eq!(state.canvas_bounds(), Some(bounds));

        let row_1_point = Point::new(
            px(40.0 + TERMINAL_PADDING_PX + 26.0),
            px(20.0 + TERMINAL_PADDING_PX + 32.0),
        );
        assert_eq!(
            state.hit_test(row_1_point, &snapshot),
            Some(TerminalCellPoint { col: 2, row: 1 })
        );

        let surface_hit = state.mouse_surface_and_position(row_1_point, &snapshot);
        assert!(surface_hit.is_some());
        if let Some((surface, _, _, cell)) = surface_hit {
            assert_eq!(surface.cell_width_px, 12);
            assert_eq!(surface.cell_height_px, 29);
            assert_eq!(cell, TerminalCellPoint { col: 2, row: 1 });
        }

        let metrics = TerminalCanvasMetrics {
            font_size_px: 20.0,
            line_height_px: zoomed_line_height,
            cell_width: px(zoomed_cell_width),
        };
        assert_eq!(metrics.font_size_px, 20.0);
        assert_eq!(metrics.line_height_px, 29.0);
    }

    #[test]
    fn dynamic_context_menu_height_and_clamping_fit_variable_item_counts_inside_viewport() {
        let min_height = estimate_terminal_context_menu_height(3, 1);
        let full_height = estimate_terminal_context_menu_height(8, 1);
        assert!(full_height > min_height);

        let (x, y) = clamp_menu_origin(
            1350.0,
            850.0,
            TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
            full_height,
            1360.0,
            860.0,
        );
        assert_eq!(
            x,
            1360.0 - TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
        assert_eq!(y, 860.0 - full_height - TERMINAL_CONTEXT_MENU_MARGIN_PX);

        let (fallback_x, fallback_y) =
            clamp_menu_origin(1350.0, 850.0, f32::NAN, -5.0, 1360.0, 860.0);
        assert_eq!(
            fallback_x,
            1360.0 - TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
        assert_eq!(
            fallback_y,
            860.0 - TERMINAL_CONTEXT_MENU_HEIGHT_PX - TERMINAL_CONTEXT_MENU_MARGIN_PX
        );
    }

    #[test]
    fn cmd_shift_c_and_cmd_click_helpers_enforce_selection_fallback_and_safe_url_policy() {
        let snapshot = sample_snapshot();
        let word_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 0 },
            TerminalCellPoint { col: 4, row: 0 },
            TerminalSelectionMode::Character,
        );
        let blank_sel = TerminalSelection::new(
            TerminalCellPoint { col: 0, row: 2 },
            TerminalCellPoint { col: 5, row: 2 },
            TerminalSelectionMode::Character,
        );

        let mut loaded_when_selected = false;
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), Some(word_sel), || {
                loaded_when_selected = true;
                Ok(Some("full visible".to_string()))
            }),
            Ok(Some("hello".to_string()))
        );
        assert!(!loaded_when_selected);

        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), Some(blank_sel), || {
                Ok(Some("full visible".to_string()))
            }),
            Ok(Some("full visible".to_string()))
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), None, || {
                Ok(Some("full visible".to_string()))
            }),
            Ok(Some("full visible".to_string()))
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), None, || Ok(
                Some(String::new())
            )),
            Ok(None)
        );
        assert_eq!(
            resolve_cmd_shift_c_copy_text::<&str>(Some(&snapshot), None, || Err("vt error")),
            Err("vt error")
        );

        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("https://example.com/osc8")
            )
            .as_deref(),
            Some("https://example.com/osc8")
        );
        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("file:///System/Applications/Calculator.app")
            ),
            None
        );
        assert_eq!(
            resolve_cmd_click_open_url(
                &snapshot,
                TerminalCellPoint { col: 1, row: 0 },
                Some("javascript:alert(1)")
            ),
            None
        );
        assert_eq!(
            resolve_cmd_click_open_url(&snapshot, TerminalCellPoint { col: 1, row: 0 }, None),
            None
        );
    }

    #[test]
    fn terminal_surface_palette_applies_theme_defaults_preserves_osc_overrides_and_keeps_light_ansi_legible()
     {
        use crate::theme::wcag_contrast_ratio;
        use code_buddy_core::{
            DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR, DEFAULT_TERMINAL_FG, TerminalCellStyle,
            TerminalPalette, ThemeColors, ThemePreset,
        };

        let mono_light = ThemeColors::from_preset(ThemePreset::MonochromeLight);
        let resolved_light =
            resolve_terminal_surface_palette(TerminalPalette::default(), mono_light);
        assert_eq!(resolved_light.default_bg.to_u32(), mono_light.terminal_bg);
        assert_eq!(resolved_light.default_fg.to_u32(), mono_light.terminal_fg);
        assert_eq!(
            resolved_light.cursor.map(TerminalRgb::to_u32),
            Some(mono_light.terminal_cursor)
        );

        let custom_osc_palette = TerminalPalette {
            default_fg: TerminalRgb {
                r: 0x11,
                g: 0x22,
                b: 0x33,
            },
            default_bg: TerminalRgb {
                r: 0x44,
                g: 0x55,
                b: 0x66,
            },
            cursor: Some(TerminalRgb {
                r: 0xAA,
                g: 0xBB,
                b: 0xCC,
            }),
        };
        assert_eq!(
            resolve_terminal_surface_palette(custom_osc_palette, mono_light),
            custom_osc_palette
        );

        let none_cursor = TerminalPalette {
            default_fg: DEFAULT_TERMINAL_FG,
            default_bg: DEFAULT_TERMINAL_BG,
            cursor: None,
        };
        let resolved_none = resolve_terminal_surface_palette(none_cursor, mono_light);
        assert_eq!(
            resolved_none.cursor.map(TerminalRgb::to_u32),
            Some(mono_light.terminal_cursor)
        );

        let ansi_colors = [
            TerminalRgb {
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            },
            TerminalRgb {
                r: 0xE5,
                g: 0xE5,
                b: 0xE5,
            },
            TerminalRgb {
                r: 0xFF,
                g: 0xFF,
                b: 0x55,
            },
            TerminalRgb {
                r: 0x55,
                g: 0xFF,
                b: 0xFF,
            },
            TerminalRgb {
                r: 0x55,
                g: 0xFF,
                b: 0x55,
            },
            TerminalRgb {
                r: 0x00,
                g: 0xFF,
                b: 0x00,
            },
            TerminalRgb {
                r: 0x00,
                g: 0xCD,
                b: 0x00,
            },
            TerminalRgb {
                r: 0xFF,
                g: 0x00,
                b: 0x00,
            },
            TerminalRgb {
                r: 0xFF,
                g: 0x00,
                b: 0xFF,
            },
            TerminalRgb {
                r: 0xC0,
                g: 0x20,
                b: 0x20,
            },
        ];
        for light_preset in [ThemePreset::MonochromeLight, ThemePreset::SlateLight] {
            let light_colors = ThemeColors::from_preset(light_preset);
            let surface =
                resolve_terminal_surface_palette(TerminalPalette::default(), light_colors);
            for ansi in ansi_colors {
                let adjusted =
                    resolve_readable_terminal_fg(ansi, surface.default_bg, surface.default_fg);
                let contrast = wcag_contrast_ratio(adjusted, surface.default_bg);
                assert!(
                    contrast >= 4.5,
                    "expected >= 4.5 contrast for ANSI {ansi:?} on {light_preset:?} ({:?}), got {contrast:.2} (adjusted={adjusted:?})",
                    surface.default_bg
                );
            }

            let inverse_white = TerminalCellStyle {
                fg: Some(TerminalRgb {
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                }),
                bg: None,
                inverse: true,
                ..TerminalCellStyle::default()
            };
            let (inv_bg, inv_fg) = resolve_cell_colors(inverse_white, surface);
            let inv_bg_rgb = inv_bg.unwrap_or(surface.default_bg);
            assert!(
                wcag_contrast_ratio(inv_bg_rgb, inv_fg) >= 4.5,
                "expected legible inverse white cell on {light_preset:?}, got bg={inv_bg_rgb:?} fg={inv_fg:?}"
            );

            let inverse_dark_bg = TerminalCellStyle {
                fg: None,
                bg: Some(TerminalRgb {
                    r: 0x10,
                    g: 0x10,
                    b: 0x10,
                }),
                inverse: true,
                ..TerminalCellStyle::default()
            };
            let (inv_dark_bg, inv_dark_fg) = resolve_cell_colors(inverse_dark_bg, surface);
            let inv_dark_bg_rgb = inv_dark_bg.unwrap_or(surface.default_bg);
            assert!(
                wcag_contrast_ratio(inv_dark_bg_rgb, inv_dark_fg) >= 4.5,
                "expected legible inverse dark-bg cell on {light_preset:?}, got bg={inv_dark_bg_rgb:?} fg={inv_dark_fg:?}"
            );

            let explicit_dark_bar = TerminalCellStyle {
                fg: None,
                bg: Some(TerminalRgb {
                    r: 0x18,
                    g: 0x18,
                    b: 0x1B,
                }),
                ..TerminalCellStyle::default()
            };
            let (bar_bg, bar_fg) = resolve_cell_colors(explicit_dark_bar, surface);
            let bar_bg_rgb = bar_bg.unwrap_or(surface.default_bg);
            assert!(
                wcag_contrast_ratio(bar_bg_rgb, bar_fg) >= 4.5,
                "expected legible default fg on explicit dark bar for {light_preset:?}"
            );
        }

        let mid_light_bg = TerminalRgb {
            r: 0xA0,
            g: 0xA0,
            b: 0xA0,
        };
        let dark_navy = TerminalRgb {
            r: 0x00,
            g: 0x00,
            b: 0x30,
        };
        assert_eq!(
            resolve_readable_terminal_fg(dark_navy, mid_light_bg, resolved_light.default_fg),
            dark_navy
        );

        let dark_colors = ThemeColors::from_preset(ThemePreset::MonochromeDark);
        let dark_surface =
            resolve_terminal_surface_palette(TerminalPalette::default(), dark_colors);
        let bright_yellow = TerminalRgb {
            r: 0xFF,
            g: 0xFF,
            b: 0x55,
        };
        assert_eq!(
            resolve_readable_terminal_fg(
                bright_yellow,
                dark_surface.default_bg,
                dark_surface.default_fg
            ),
            bright_yellow
        );
        assert_ne!(DEFAULT_TERMINAL_CURSOR.to_u32(), mono_light.terminal_cursor);
    }
}
