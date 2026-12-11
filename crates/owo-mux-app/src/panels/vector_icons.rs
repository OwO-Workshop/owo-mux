//! Canonical Figma Page 17.2 (`80:2`) GPU-native vector chrome and action icons
//! parsed from `.owo-spec/assets/ui-icons/svg/*.svg` and painted directly on Metal
//! via GPUI `PathBuilder` (avoiding GPUI 0.2.2's `ImageFormat::Svg` RGBA/BGRA swizzle bug).

use std::sync::OnceLock;

use gpui::{
    AnyElement, Bounds, Hsla, PathBuilder, Pixels, Window, canvas, point, prelude::*, px, rgb,
};

/// Canonical stroke width in logical pixels for Page 17.2 Row A utility tile icons (`1.5px`).
#[cfg(test)]
pub(crate) const UTILITY_ICON_STROKE_PX: f32 = 1.5;
/// Canonical stroke width in logical pixels for Page 17.2 canonical action icons (`1.75px`).
pub(crate) const ACTION_ICON_STROKE_PX: f32 = 1.75;
/// Normalized viewBox side length matching Figma Page 17.2 `24×24` icon components.
const VIEWBOX: f32 = 24.0;
/// Fallback SVG stroke width when an embedded `<path>` omits `stroke-width`.
const DEFAULT_SVG_STROKE_WIDTH: f32 = ACTION_ICON_STROKE_PX;
/// Lower clamp in logical pixels for scaled strokes so fine details stay visible on Retina displays.
const MIN_SCALED_STROKE_PX: f32 = 0.5;

const TICKETS_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/tickets.svg");
const ARTIFACTS_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/artifacts.svg");
const DICTATION_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/dictation.svg");
const HELPER_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/helper.svg");
const CLOSE_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/close.svg");
const REFRESH_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/refresh.svg");
const EXTERNAL_LINK_SVG: &str =
    include_str!("../../../../.owo-spec/assets/ui-icons/svg/external-link.svg");
const LINK_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/link.svg");
const SESSIONS_SVG: &str = include_str!("../../../../.owo-spec/assets/ui-icons/svg/sessions.svg");
const SESSION_TERMINAL_SVG: &str =
    include_str!("../../../../.owo-spec/assets/ui-icons/svg/session-terminal.svg");
const SESSION_REMOTE_SVG: &str =
    include_str!("../../../../.owo-spec/assets/ui-icons/svg/session-remote.svg");
const SESSION_BROWSER_SVG: &str =
    include_str!("../../../../.owo-spec/assets/ui-icons/svg/session-browser.svg");
const SESSION_APP_SVG: &str =
    include_str!("../../../../.owo-spec/assets/ui-icons/svg/session-app.svg");

static TICKETS_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static ARTIFACTS_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static DICTATION_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static HELPER_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static CLOSE_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static REFRESH_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static EXTERNAL_LINK_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static LINK_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static SESSIONS_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static SESSION_TERMINAL_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static SESSION_REMOTE_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static SESSION_BROWSER_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();
static SESSION_APP_ICON: OnceLock<ParsedSvgIcon> = OnceLock::new();

/// Paint color source parsed from an SVG `fill` or `stroke` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SvgPaint {
    CurrentColor,
    FixedRgb(u32),
}

/// Resolved SVG paint plus alpha multiplier (`fill-opacity` / `stroke-opacity`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct SvgPaintStyle {
    paint: SvgPaint,
    opacity: f32,
}

/// Normalized absolute vector drawing command in `24×24` SVG viewBox space.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SvgCommand {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    CubicTo {
        c1: (f32, f32),
        c2: (f32, f32),
        to: (f32, f32),
    },
    Close,
}

/// Parsed `<path>` element from a canonical `.owo-spec` SVG icon.
#[derive(Debug, Clone, PartialEq)]
struct ParsedSvgPath {
    commands: Vec<SvgCommand>,
    fill: Option<SvgPaintStyle>,
    stroke: Option<SvgPaintStyle>,
    stroke_width: f32,
}

/// Cached parsed representation of a `24×24` Figma SVG icon.
#[derive(Debug, Clone, PartialEq)]
struct ParsedSvgIcon {
    paths: Vec<ParsedSvgPath>,
}

/// Maps normalized `24×24` viewBox coordinates `(vx, vy)` into screen-space GPUI `Pixels` within `bounds`.
#[inline]
fn vb_point(bounds: Bounds<Pixels>, vx: f32, vy: f32) -> gpui::Point<Pixels> {
    let x = f32::from(bounds.origin.x) + (vx / VIEWBOX) * f32::from(bounds.size.width);
    let y = f32::from(bounds.origin.y) + (vy / VIEWBOX) * f32::from(bounds.size.height);
    point(px(x), px(y))
}

/// Resolves an `SvgPaintStyle` against the caller's `currentColor` RGB hex value.
#[inline]
fn resolve_paint_hsla(style: SvgPaintStyle, current_color: u32) -> Hsla {
    let base_rgb = match style.paint {
        SvgPaint::CurrentColor => current_color,
        SvgPaint::FixedRgb(fixed) => fixed,
    };
    let mut color: Hsla = rgb(base_rgb).into();
    color.a *= style.opacity;
    color
}

/// Extracts an XML attribute value `name="..."` from an opening tag slice with exact name boundary matching.
fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let needle = name.as_bytes();
    let mut start = 0;
    while start + needle.len() + 2 <= bytes.len() {
        let rel = tag[start..].find(name)?;
        let pos = start + rel;
        let boundary_ok = pos > 0 && bytes[pos - 1].is_ascii_whitespace();
        let after = pos + needle.len();
        if boundary_ok && after + 1 < bytes.len() && bytes[after] == b'=' && bytes[after + 1] == b'"'
        {
            let val_start = after + 2;
            let rest = &tag[val_start..];
            let end = rest.find('"')?;
            return Some(&rest[..end]);
        }
        start = pos + 1;
    }
    None
}

/// Parses an SVG paint attribute (`currentColor`, `#RRGGBB`, or `var(--token, #RRGGBB)`).
fn parse_paint_color(raw: &str) -> Option<SvgPaint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        return Some(SvgPaint::CurrentColor);
    }
    let hash_idx = trimmed.find('#')?;
    let hex_candidate = &trimmed[hash_idx + 1..];
    let hex_digits: String = hex_candidate
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    if hex_digits.len() == 6 {
        u32::from_str_radix(&hex_digits, 16)
            .ok()
            .map(SvgPaint::FixedRgb)
    } else {
        None
    }
}

/// Parses an SVG opacity attribute into `[0.0, 1.0]`, defaulting to `1.0`.
fn parse_opacity(raw: Option<&str>) -> f32 {
    raw.and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .map_or(1.0, |value| value.clamp(0.0, 1.0))
}

/// Parses an SVG `stroke-width` attribute, falling back to `DEFAULT_SVG_STROKE_WIDTH`.
fn parse_stroke_width(raw: Option<&str>) -> f32 {
    raw.and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(DEFAULT_SVG_STROKE_WIDTH)
}

/// Cursor over an SVG `d="..."` path string for zero-allocation tokenization.
struct PathCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_separators(&mut self) {
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_whitespace() || self.bytes[self.pos] == b',')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_separators();
        self.bytes.get(self.pos).copied()
    }

    fn next_number(&mut self) -> Option<f32> {
        self.skip_separators();
        let start = self.pos;
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
        {
            self.pos += 1;
        }
        let mut saw_digit = false;
        let mut saw_dot = false;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'0'..=b'9' => {
                    saw_digit = true;
                    self.pos += 1;
                }
                b'.' if !saw_dot => {
                    saw_dot = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if !saw_digit {
            self.pos = start;
            return None;
        }
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'e' || self.bytes[self.pos] == b'E')
        {
            let exp_start = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
            {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                exp_digits = true;
                self.pos += 1;
            }
            if !exp_digits {
                self.pos = exp_start;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let parsed = slice.parse::<f32>().ok()?;
        parsed.is_finite().then_some(parsed)
    }
}

/// Parses an SVG `<path d="...">` data string (`M/m`, `L/l`, `H/h`, `V/v`, `C/c`, `Z/z`) into absolute commands.
fn parse_svg_path_data(d: &str) -> Vec<SvgCommand> {
    let mut cursor = PathCursor::new(d);
    let mut commands = Vec::new();
    let mut current_cmd: Option<u8> = None;
    let mut cur = (0.0_f32, 0.0_f32);
    let mut subpath_start = (0.0_f32, 0.0_f32);

    while let Some(next_byte) = cursor.peek() {
        let cmd = if next_byte.is_ascii_alphabetic() {
            cursor.pos += 1;
            current_cmd = Some(next_byte);
            next_byte
        } else if let Some(prev) = current_cmd {
            match prev {
                b'M' => b'L',
                b'm' => b'l',
                other => other,
            }
        } else {
            break;
        };

        match cmd {
            b'M' | b'm' => {
                let (Some(x), Some(y)) = (cursor.next_number(), cursor.next_number()) else {
                    break;
                };
                let target = if cmd == b'm' {
                    (cur.0 + x, cur.1 + y)
                } else {
                    (x, y)
                };
                cur = target;
                subpath_start = target;
                commands.push(SvgCommand::MoveTo(target.0, target.1));
            }
            b'L' | b'l' => {
                let (Some(x), Some(y)) = (cursor.next_number(), cursor.next_number()) else {
                    break;
                };
                let target = if cmd == b'l' {
                    (cur.0 + x, cur.1 + y)
                } else {
                    (x, y)
                };
                cur = target;
                commands.push(SvgCommand::LineTo(target.0, target.1));
            }
            b'H' | b'h' => {
                let Some(x) = cursor.next_number() else {
                    break;
                };
                let nx = if cmd == b'h' { cur.0 + x } else { x };
                cur = (nx, cur.1);
                commands.push(SvgCommand::LineTo(cur.0, cur.1));
            }
            b'V' | b'v' => {
                let Some(y) = cursor.next_number() else {
                    break;
                };
                let ny = if cmd == b'v' { cur.1 + y } else { y };
                cur = (cur.0, ny);
                commands.push(SvgCommand::LineTo(cur.0, cur.1));
            }
            b'C' | b'c' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    cursor.next_number(),
                    cursor.next_number(),
                    cursor.next_number(),
                    cursor.next_number(),
                    cursor.next_number(),
                    cursor.next_number(),
                ) else {
                    break;
                };
                let (c1, c2, to) = if cmd == b'c' {
                    (
                        (cur.0 + x1, cur.1 + y1),
                        (cur.0 + x2, cur.1 + y2),
                        (cur.0 + x, cur.1 + y),
                    )
                } else {
                    ((x1, y1), (x2, y2), (x, y))
                };
                cur = to;
                commands.push(SvgCommand::CubicTo { c1, c2, to });
            }
            b'Z' | b'z' => {
                cur = subpath_start;
                commands.push(SvgCommand::Close);
                current_cmd = None;
            }
            _ => break,
        }
    }

    commands
}

/// Parses every `<path ...>` element in a canonical `.owo-spec` SVG document without panicking.
fn parse_svg_icon(svg: &str) -> ParsedSvgIcon {
    let mut paths = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = svg[cursor..].find("<path") {
        let tag_start = cursor + rel;
        let Some(tag_end_rel) = svg[tag_start..].find('>') else {
            break;
        };
        let tag = &svg[tag_start..=tag_start + tag_end_rel];
        cursor = tag_start + tag_end_rel + 1;

        let Some(d) = extract_attr(tag, "d") else {
            continue;
        };
        let commands = parse_svg_path_data(d);
        if commands.is_empty() {
            continue;
        }
        let fill = extract_attr(tag, "fill")
            .and_then(parse_paint_color)
            .map(|paint| SvgPaintStyle {
                paint,
                opacity: parse_opacity(extract_attr(tag, "fill-opacity")),
            });
        let stroke = extract_attr(tag, "stroke")
            .and_then(parse_paint_color)
            .map(|paint| SvgPaintStyle {
                paint,
                opacity: parse_opacity(extract_attr(tag, "stroke-opacity")),
            });
        let stroke_width = parse_stroke_width(extract_attr(tag, "stroke-width"));
        paths.push(ParsedSvgPath {
            commands,
            fill,
            stroke,
            stroke_width,
        });
    }
    ParsedSvgIcon { paths }
}

/// Replays parsed SVG path commands onto a GPUI `PathBuilder` scaled into `bounds`.
fn replay_commands(builder: &mut PathBuilder, commands: &[SvgCommand], bounds: Bounds<Pixels>) {
    for &cmd in commands {
        match cmd {
            SvgCommand::MoveTo(x, y) => builder.move_to(vb_point(bounds, x, y)),
            SvgCommand::LineTo(x, y) => builder.line_to(vb_point(bounds, x, y)),
            SvgCommand::CubicTo { c1, c2, to } => builder.cubic_bezier_to(
                vb_point(bounds, to.0, to.1),
                vb_point(bounds, c1.0, c1.1),
                vb_point(bounds, c2.0, c2.1),
            ),
            SvgCommand::Close => builder.close(),
        }
    }
}

/// Paints a cached `.owo-spec` SVG icon directly onto Metal via `gpui::canvas` and `PathBuilder`.
fn paint_svg_icon(icon: &'static ParsedSvgIcon, color: u32, size_px: f32) -> AnyElement {
    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, (), window: &mut Window, _cx| {
            let scale = (f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / VIEWBOX)
                .max(0.0);
            for svg_path in &icon.paths {
                if let Some(fill_style) = svg_path.fill {
                    let mut builder = PathBuilder::fill();
                    replay_commands(&mut builder, &svg_path.commands, bounds);
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, resolve_paint_hsla(fill_style, color));
                    }
                }
                if let Some(stroke_style) = svg_path.stroke {
                    let stroke_px = (svg_path.stroke_width * scale).max(MIN_SCALED_STROKE_PX);
                    let mut builder = PathBuilder::stroke(px(stroke_px));
                    replay_commands(&mut builder, &svg_path.commands, bounds);
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, resolve_paint_hsla(stroke_style, color));
                    }
                }
            }
        },
    )
    .flex_shrink_0()
    .size(px(size_px))
    .into_any_element()
}

/// Returns the lazily parsed canonical `tickets.svg` icon.
fn tickets_icon() -> &'static ParsedSvgIcon {
    TICKETS_ICON.get_or_init(|| parse_svg_icon(TICKETS_SVG))
}

/// Returns the lazily parsed canonical `artifacts.svg` icon.
fn artifacts_icon() -> &'static ParsedSvgIcon {
    ARTIFACTS_ICON.get_or_init(|| parse_svg_icon(ARTIFACTS_SVG))
}

/// Returns the lazily parsed canonical `dictation.svg` icon.
fn dictation_icon() -> &'static ParsedSvgIcon {
    DICTATION_ICON.get_or_init(|| parse_svg_icon(DICTATION_SVG))
}

/// Returns the lazily parsed canonical `helper.svg` icon.
fn helper_icon() -> &'static ParsedSvgIcon {
    HELPER_ICON.get_or_init(|| parse_svg_icon(HELPER_SVG))
}

/// Returns the lazily parsed canonical `close.svg` icon.
fn close_icon() -> &'static ParsedSvgIcon {
    CLOSE_ICON.get_or_init(|| parse_svg_icon(CLOSE_SVG))
}

/// Returns the lazily parsed canonical `refresh.svg` icon.
fn refresh_icon() -> &'static ParsedSvgIcon {
    REFRESH_ICON.get_or_init(|| parse_svg_icon(REFRESH_SVG))
}

/// Returns the lazily parsed canonical `external-link.svg` icon.
fn external_link_icon() -> &'static ParsedSvgIcon {
    EXTERNAL_LINK_ICON.get_or_init(|| parse_svg_icon(EXTERNAL_LINK_SVG))
}

/// Returns the lazily parsed canonical `link.svg` icon.
fn link_icon() -> &'static ParsedSvgIcon {
    LINK_ICON.get_or_init(|| parse_svg_icon(LINK_SVG))
}

/// Returns the lazily parsed canonical `sessions.svg` icon.
fn sessions_icon() -> &'static ParsedSvgIcon {
    SESSIONS_ICON.get_or_init(|| parse_svg_icon(SESSIONS_SVG))
}

/// Returns the lazily parsed canonical `session-terminal.svg` icon.
fn session_terminal_icon() -> &'static ParsedSvgIcon {
    SESSION_TERMINAL_ICON.get_or_init(|| parse_svg_icon(SESSION_TERMINAL_SVG))
}

/// Returns the lazily parsed canonical `session-remote.svg` icon.
fn session_remote_icon() -> &'static ParsedSvgIcon {
    SESSION_REMOTE_ICON.get_or_init(|| parse_svg_icon(SESSION_REMOTE_SVG))
}

/// Returns the lazily parsed canonical `session-browser.svg` icon.
fn session_browser_icon() -> &'static ParsedSvgIcon {
    SESSION_BROWSER_ICON.get_or_init(|| parse_svg_icon(SESSION_BROWSER_SVG))
}

/// Returns the lazily parsed canonical `session-app.svg` icon.
fn session_app_icon() -> &'static ParsedSvgIcon {
    SESSION_APP_ICON.get_or_init(|| parse_svg_icon(SESSION_APP_SVG))
}

/// Renders the Figma Page 17.2 `Tickets` vector ticket-stub icon from `.owo-spec/assets/ui-icons/svg/tickets.svg`.
pub(crate) fn render_ticket_stub_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(tickets_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 `Artifacts` vector folded-page document icon from `.owo-spec/assets/ui-icons/svg/artifacts.svg`.
pub(crate) fn render_document_page_vector_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(artifacts_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 `Dictation` vector microphone icon from `.owo-spec/assets/ui-icons/svg/dictation.svg`.
pub(crate) fn render_microphone_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(dictation_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 `Helper` vector terminal-prompt (`>_`) + sparkle icon from `.owo-spec/assets/ui-icons/svg/helper.svg`.
pub(crate) fn render_helper_terminal_sparkle_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(helper_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/close` (`×`) action icon from `.owo-spec/assets/ui-icons/svg/close.svg`.
pub(crate) fn render_close_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(close_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/refresh` (`↻`) action icon from `.owo-spec/assets/ui-icons/svg/refresh.svg`.
pub(crate) fn render_refresh_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(refresh_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/external-link` (`↗`) pop-out action icon from `.owo-spec/assets/ui-icons/svg/external-link.svg`.
pub(crate) fn render_pop_out_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(external_link_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/link` (Copy URL) action icon from `.owo-spec/assets/ui-icons/svg/link.svg`.
pub(crate) fn render_link_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(link_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/sessions` icon from `.owo-spec/assets/ui-icons/svg/sessions.svg`.
pub(crate) fn render_sessions_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(sessions_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/session-terminal` icon from `.owo-spec/assets/ui-icons/svg/session-terminal.svg`.
pub(crate) fn render_session_terminal_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(session_terminal_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/session-remote` icon from `.owo-spec/assets/ui-icons/svg/session-remote.svg`.
pub(crate) fn render_session_remote_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(session_remote_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/session-browser` icon from `.owo-spec/assets/ui-icons/svg/session-browser.svg`.
pub(crate) fn render_session_browser_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(session_browser_icon(), color, size_px)
}

/// Renders the Figma Page 17.2 canonical `icon/session-app` icon from `.owo-spec/assets/ui-icons/svg/session-app.svg`.
pub(crate) fn render_session_app_icon(color: u32, size_px: f32) -> AnyElement {
    paint_svg_icon(session_app_icon(), color, size_px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_stroke_widths_match_figma_page_17_2() {
        const {
            assert!(UTILITY_ICON_STROKE_PX == 1.5);
            assert!(ACTION_ICON_STROKE_PX == 1.75);
            assert!(VIEWBOX == 24.0);
        }
    }

    #[test]
    fn all_thirteen_embedded_figma_svgs_parse_with_non_empty_in_bounds_geometry() {
        let icons: [(&str, &ParsedSvgIcon, usize); 13] = [
            ("tickets", tickets_icon(), 4),
            ("artifacts", artifacts_icon(), 3),
            ("dictation", dictation_icon(), 4),
            ("helper", helper_icon(), 4),
            ("close", close_icon(), 1),
            ("refresh", refresh_icon(), 2),
            ("external-link", external_link_icon(), 2),
            ("link", link_icon(), 3),
            ("sessions", sessions_icon(), 3),
            ("session-terminal", session_terminal_icon(), 3),
            ("session-remote", session_remote_icon(), 3),
            ("session-browser", session_browser_icon(), 4),
            ("session-app", session_app_icon(), 4),
        ];

        for (name, icon, expected_paths) in icons {
            assert_eq!(
                icon.paths.len(),
                expected_paths,
                "{name}.svg path count mismatch"
            );
            for (idx, path) in icon.paths.iter().enumerate() {
                assert!(
                    !path.commands.is_empty(),
                    "{name}.svg path {idx} has empty commands"
                );
                assert!(
                    path.fill.is_some() || path.stroke.is_some(),
                    "{name}.svg path {idx} has neither fill nor stroke"
                );
                for &cmd in &path.commands {
                    match cmd {
                        SvgCommand::MoveTo(x, y) | SvgCommand::LineTo(x, y) => {
                            assert!(
                                (0.0..=VIEWBOX).contains(&x) && (0.0..=VIEWBOX).contains(&y),
                                "{name}.svg path {idx} point ({x}, {y}) outside 24x24 viewBox"
                            );
                        }
                        SvgCommand::CubicTo { c1, c2, to } => {
                            for (px, py) in [c1, c2, to] {
                                assert!(
                                    (0.0..=VIEWBOX).contains(&px) && (0.0..=VIEWBOX).contains(&py),
                                    "{name}.svg path {idx} cubic point ({px}, {py}) outside 24x24 viewBox"
                                );
                            }
                        }
                        SvgCommand::Close => {}
                    }
                }
            }
        }
    }

    #[test]
    fn embedded_svg_paint_and_opacity_attributes_are_preserved() {
        let tickets = tickets_icon();
        assert_eq!(
            tickets.paths[0].stroke,
            Some(SvgPaintStyle {
                paint: SvgPaint::CurrentColor,
                opacity: 0.65,
            })
        );
        assert_eq!(
            tickets.paths[1].fill,
            Some(SvgPaintStyle {
                paint: SvgPaint::FixedRgb(0x1A1D24),
                opacity: 1.0,
            })
        );

        let dictation = dictation_icon();
        assert_eq!(
            dictation.paths[0].fill,
            Some(SvgPaintStyle {
                paint: SvgPaint::CurrentColor,
                opacity: 0.1,
            })
        );
        assert!((dictation.paths[1].stroke_width - 1.45).abs() < 1e-4);

        let helper = helper_icon();
        assert_eq!(
            helper.paths[3].fill,
            Some(SvgPaintStyle {
                paint: SvgPaint::CurrentColor,
                opacity: 1.0,
            })
        );
        assert!((helper.paths[3].stroke_width - 0.9).abs() < 1e-4);
    }

    #[test]
    fn extract_attr_respects_attribute_name_boundaries() {
        let tag = r#"<path stroke-width="1.65" stroke-opacity="0.85" stroke="currentColor" />"#;
        assert_eq!(extract_attr(tag, "stroke-width"), Some("1.65"));
        assert_eq!(extract_attr(tag, "stroke-opacity"), Some("0.85"));
        assert_eq!(extract_attr(tag, "stroke"), Some("currentColor"));
        assert_eq!(extract_attr(tag, "fill"), None);
    }

    #[test]
    fn parse_paint_color_handles_current_color_hex_var_and_invalid() {
        assert_eq!(
            parse_paint_color("currentColor"),
            Some(SvgPaint::CurrentColor)
        );
        assert_eq!(
            parse_paint_color("var(--surface, #1A1D24)"),
            Some(SvgPaint::FixedRgb(0x1A1D24))
        );
        assert_eq!(
            parse_paint_color("#abcdef"),
            Some(SvgPaint::FixedRgb(0xABCDEF))
        );
        assert_eq!(parse_paint_color("none"), None);
        assert_eq!(parse_paint_color(""), None);
        assert_eq!(parse_paint_color("#123"), None);
    }

    #[test]
    fn malformed_svg_inputs_never_panic() {
        assert!(parse_svg_icon("").paths.is_empty());
        assert!(parse_svg_icon("<path").paths.is_empty());
        assert!(parse_svg_icon(r#"<path d="M nope" />"#).paths.is_empty());
        assert!(parse_svg_icon(r#"<path d="C 1 2 3" />"#).paths.is_empty());

        let partial = parse_svg_icon(
            r##"<path d="M1 2L3 4" stroke="#zzzzzz" stroke-width="-5" stroke-opacity="99" />"##,
        );
        assert_eq!(partial.paths.len(), 1);
        assert_eq!(partial.paths[0].stroke, None);
        assert!((partial.paths[0].stroke_width - DEFAULT_SVG_STROKE_WIDTH).abs() < 1e-4);
    }
}
