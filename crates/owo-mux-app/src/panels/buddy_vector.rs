//! Canonical Figma Page 17.2 Row C (`111:68–111:83`) GPU-native Vector Buddies
//! parsed directly from `.owo-spec/assets/owo-buddies/svg/*.svg` and painted on Metal
//! via GPUI `canvas` + `PathBuilder` + `linear_gradient`.

use std::collections::HashMap;
use std::sync::OnceLock;

use gpui::{
    AnyElement, Bounds, Hsla, PathBuilder, Pixels, Window, canvas, linear_color_stop,
    linear_gradient, point, prelude::*, px, rgba,
};
use owo_mux_core::{BuddyPose, StandardBuddy, ThemeColors};

use crate::standard_pack::{OWO_SNOOZING_LUMA_SCALE, OWO_WARM_WHITE_SOFT_RGB};

/// Canonical Figma Page 17.2 Row C viewBox side length (`44×44`).
pub(crate) const BUDDY_VECTOR_VIEWBOX: f32 = 44.0;
/// White-blend weight for the top anodized highlight gradient stop.
const ANODIZED_HIGHLIGHT_BLEND: f32 = 0.30;
/// Shade multiplier for the bottom anodized depth gradient stop.
const ANODIZED_SHADE_SCALE: f32 = 0.74;
/// Fallback gradient angle (top-left to bottom-right) when a gradient id is absent.
const DEFAULT_GRADIENT_ANGLE_DEG: f32 = 135.0;
/// Vertical squash factor applied to eye paths during the Typing blink frame.
const BLINK_EYE_SCALE_Y: f32 = 0.25;
/// Vertical hop offset in `44×44` viewBox units for odd `BuddyPose::Waving` frames.
const WAVING_HOP_VB: f32 = -1.2;
/// Horizontal jitter amplitude in `44×44` viewBox units for `BuddyPose::Alarmed` frames.
const ALARMED_SHAKE_VB: f32 = 1.0;

/// Embedded clean Figma Page 17.2 Row C `44×44` SVGs from `.owo-spec/assets/owo-buddies/svg/`.
const EMBEDDED_BUDDY_SVGS: [&str; 16] = [
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/pincer.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/owo_bot.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/neko.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/clack.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/pip.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/hex.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/spark.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/wisp.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/hoot.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/squid.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/sprout.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/byte.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/moth.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/bolt.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/shell.svg"),
    include_str!("../../../../.owo-spec/assets/owo-buddies/svg/cloud.svg"),
];

/// Absolute SVG path command in `44×44` viewBox coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SvgPathCmd {
    /// Starts a new subpath at `(x, y)`.
    MoveTo(f32, f32),
    /// Appends a straight line segment to `(x, y)`.
    LineTo(f32, f32),
    /// Appends a cubic Bézier curve with control points `c1`, `c2` and endpoint `to`.
    CubicTo {
        c1: (f32, f32),
        c2: (f32, f32),
        to: (f32, f32),
    },
    /// Closes the current subpath.
    Close,
}

/// Semantic paint binding for one path inside a Vector Buddy SVG.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BuddyPathPaint {
    /// Primary anodized body fill using a theme-derived linear gradient at `angle_deg`.
    BodyFill { angle_deg: f32 },
    /// Appendage stroke (legs, antennae, tentacles, tail, pins) bound to the theme body slot.
    BodyStroke { width_vb: f32 },
    /// Top specular sheen overlay (`fill="white"` with `opacity="0.22"`).
    SpecularHighlight { opacity: f32 },
    /// Crisp warm-white eye or facial fill (`#FFFFFF`, or `#ECEAE4` when snoozing).
    EyeFill,
    /// Crisp warm-white mouth stroke (`#FFFFFF`, or `#ECEAE4` when snoozing).
    MouthStroke { width_vb: f32 },
}

/// One parsed SVG `<path>` element with its semantic paint role and vertical center.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BuddyVectorPath {
    /// Parsed absolute path commands in `44×44` viewBox coordinates.
    pub(crate) commands: Vec<SvgPathCmd>,
    /// Theme-adaptive paint classification.
    pub(crate) paint: BuddyPathPaint,
    /// Vertical midpoint of the path's vertices in `44×44` coordinates (used for eye blink squash).
    pub(crate) center_y: f32,
}

/// Parsed vector descriptor for one canonical `44×44` Figma Page 17.2 Vector Buddy.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BuddyVectorArt {
    /// Ordered paths matching the source SVG painter's order.
    pub(crate) paths: Vec<BuddyVectorPath>,
}

/// Resolved `#4 Anodized Duo-Tone` palette for one Buddy render pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AnodizedBuddyPalette {
    /// Top specular highlight stop RGB for the anodized body gradient.
    pub(crate) highlight_rgb: [u8; 3],
    /// Semantic slot base RGB used for appendage strokes.
    pub(crate) base_rgb: [u8; 3],
    /// Deeper anodized bottom stop RGB for the body gradient.
    pub(crate) shade_rgb: [u8; 3],
    /// Warm-white RGB for eyes and mouth (`#FFFFFF` or `#ECEAE4` when snoozing).
    pub(crate) eye_rgb: [u8; 3],
    /// Multiplier applied to specular highlight opacity (`0.5` when snoozing).
    pub(crate) specular_scale: f32,
}

static PARSED_BUDDY_ART: OnceLock<[Result<BuddyVectorArt, String>; 16]> = OnceLock::new();

/// Returns the lazily parsed canonical `BuddyVectorArt` for `buddy`.
pub(crate) fn buddy_vector_art(buddy: StandardBuddy) -> Result<&'static BuddyVectorArt, String> {
    let table = PARSED_BUDDY_ART.get_or_init(|| {
        std::array::from_fn(|idx| parse_buddy_svg(EMBEDDED_BUDDY_SVGS[idx]))
    });
    table[buddy.index()].as_ref().map_err(Clone::clone)
}

/// Computes the theme-adaptive `#4 Anodized Duo-Tone` palette for `(buddy, pose, colors)`.
pub(crate) fn anodized_buddy_palette(
    buddy: StandardBuddy,
    pose: BuddyPose,
    colors: &ThemeColors,
) -> AnodizedBuddyPalette {
    let slot_rgb = buddy.theme_body_rgb(colors);
    let base_rgb = if pose == BuddyPose::Snoozing {
        scale_rgb(slot_rgb, OWO_SNOOZING_LUMA_SCALE)
    } else {
        slot_rgb
    };
    let highlight_rgb = blend_toward_white(base_rgb, ANODIZED_HIGHLIGHT_BLEND);
    let shade_rgb = scale_rgb(base_rgb, ANODIZED_SHADE_SCALE);
    let (eye_rgb, specular_scale) = if pose == BuddyPose::Snoozing {
        (OWO_WARM_WHITE_SOFT_RGB, 0.5)
    } else {
        (StandardBuddy::warm_white_eye_rgb(), 1.0)
    };

    AnodizedBuddyPalette {
        highlight_rgb,
        base_rgb,
        shade_rgb,
        eye_rgb,
        specular_scale,
    }
}

/// Renders one canonical Figma Page 17.2 Vector Buddy natively on GPUI Metal via `canvas` + `PathBuilder`.
pub(crate) fn render_vector_buddy(
    buddy: StandardBuddy,
    pose: BuddyPose,
    frame_index: usize,
    size_px: f32,
    colors: ThemeColors,
) -> AnyElement {
    let palette = anodized_buddy_palette(buddy, pose, &colors);
    let (offset_x_vb, offset_y_vb, blink_eyes) = pose_animation_transform(pose, frame_index);

    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, (), window: &mut Window, _cx| {
            let Ok(art) = buddy_vector_art(buddy) else {
                return;
            };
            paint_buddy_vector_art(art, palette, offset_x_vb, offset_y_vb, blink_eyes, bounds, window);
        },
    )
    .flex_shrink_0()
    .size(px(size_px))
    .into_any_element()
}

/// Computes `(offset_x_vb, offset_y_vb, blink_eyes)` in `44×44` viewBox space for `(pose, frame_index)`.
const fn pose_animation_transform(pose: BuddyPose, frame_index: usize) -> (f32, f32, bool) {
    match pose {
        BuddyPose::Typing => (0.0, 0.0, frame_index % 8 == 6),
        BuddyPose::Waving => (0.0, if frame_index % 2 == 1 { WAVING_HOP_VB } else { 0.0 }, false),
        BuddyPose::Snoozing => (0.0, 0.0, false),
        BuddyPose::Alarmed => (
            if frame_index.is_multiple_of(2) {
                -ALARMED_SHAKE_VB
            } else {
                ALARMED_SHAKE_VB
            },
            0.0,
            false,
        ),
    }
}

/// Paints a parsed `BuddyVectorArt` directly onto GPUI's Metal canvas within `bounds`.
fn paint_buddy_vector_art(
    art: &BuddyVectorArt,
    palette: AnodizedBuddyPalette,
    offset_x_vb: f32,
    offset_y_vb: f32,
    blink_eyes: bool,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 1.0 || h < 1.0 {
        return;
    }
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let sx = w / BUDDY_VECTOR_VIEWBOX;
    let sy = h / BUDDY_VECTOR_VIEWBOX;

    let highlight_hsla = rgb_to_hsla(palette.highlight_rgb, 1.0);
    let base_hsla = rgb_to_hsla(palette.base_rgb, 1.0);
    let shade_hsla = rgb_to_hsla(palette.shade_rgb, 1.0);
    let eye_hsla = rgb_to_hsla(palette.eye_rgb, 1.0);

    for path_spec in &art.paths {
        let squash_eye = blink_eyes && matches!(path_spec.paint, BuddyPathPaint::EyeFill);
        let map_pt = |vx: f32, vy: f32| {
            let y_adj = if squash_eye {
                path_spec.center_y + (vy - path_spec.center_y) * BLINK_EYE_SCALE_Y
            } else {
                vy
            };
            point(
                px(ox + (vx + offset_x_vb) * sx),
                px(oy + (y_adj + offset_y_vb) * sy),
            )
        };

        let mut builder = match path_spec.paint {
            BuddyPathPaint::BodyFill { .. }
            | BuddyPathPaint::SpecularHighlight { .. }
            | BuddyPathPaint::EyeFill => PathBuilder::fill(),
            BuddyPathPaint::BodyStroke { width_vb } | BuddyPathPaint::MouthStroke { width_vb } => {
                PathBuilder::stroke(px((width_vb * sx).max(0.75)))
            }
        };

        if !apply_svg_commands(&mut builder, &path_spec.commands, map_pt) {
            continue;
        }
        let Ok(gpui_path) = builder.build() else {
            continue;
        };

        match path_spec.paint {
            BuddyPathPaint::BodyFill { angle_deg } => {
                let gradient = linear_gradient(
                    angle_deg,
                    linear_color_stop(highlight_hsla, 0.0),
                    linear_color_stop(shade_hsla, 1.0),
                );
                window.paint_path(gpui_path, gradient);
            }
            BuddyPathPaint::BodyStroke { .. } => {
                window.paint_path(gpui_path, base_hsla);
            }
            BuddyPathPaint::SpecularHighlight { opacity } => {
                let spec_hsla = rgb_to_hsla([255, 255, 255], opacity * palette.specular_scale);
                window.paint_path(gpui_path, spec_hsla);
            }
            BuddyPathPaint::EyeFill | BuddyPathPaint::MouthStroke { .. } => {
                window.paint_path(gpui_path, eye_hsla);
            }
        }
    }
}

/// Feeds parsed `SvgPathCmd` commands into `builder` using `map_pt`.
fn apply_svg_commands(
    builder: &mut PathBuilder,
    commands: &[SvgPathCmd],
    map_pt: impl Fn(f32, f32) -> gpui::Point<Pixels>,
) -> bool {
    let mut has_geometry = false;
    for &cmd in commands {
        match cmd {
            SvgPathCmd::MoveTo(x, y) => {
                builder.move_to(map_pt(x, y));
                has_geometry = true;
            }
            SvgPathCmd::LineTo(x, y) => {
                builder.line_to(map_pt(x, y));
            }
            SvgPathCmd::CubicTo { c1, c2, to } => {
                builder.cubic_bezier_to(
                    map_pt(to.0, to.1),
                    map_pt(c1.0, c1.1),
                    map_pt(c2.0, c2.1),
                );
            }
            SvgPathCmd::Close => {
                builder.close();
            }
        }
    }
    has_geometry
}

/// Parses one clean `44×44` Figma Page 17.2 Vector Buddy SVG into a `BuddyVectorArt`.
pub(crate) fn parse_buddy_svg(svg: &str) -> Result<BuddyVectorArt, String> {
    let gradients = parse_linear_gradient_angles(svg);
    let mut paths = Vec::new();
    let mut cursor = svg;

    while let Some(start) = cursor.find("<path") {
        let after_tag = &cursor[start + 5..];
        let Some(end) = after_tag.find('>') else {
            return Err("unterminated <path> element in buddy SVG".to_string());
        };
        let attrs = &after_tag[..end];
        cursor = &after_tag[end + 1..];

        let d = extract_attr(attrs, "d")
            .ok_or_else(|| "buddy SVG <path> missing d attribute".to_string())?;
        let commands = parse_svg_path_d(d)?;
        if commands.is_empty() {
            continue;
        }
        let paint = classify_path_paint(attrs, &gradients)?;
        let center_y = compute_commands_center_y(&commands);
        paths.push(BuddyVectorPath {
            commands,
            paint,
            center_y,
        });
    }

    if paths.is_empty() {
        return Err("buddy SVG contained zero <path> elements".to_string());
    }
    Ok(BuddyVectorArt { paths })
}

/// Extracts CSS linear-gradient angles from `<linearGradient id="..." x1 y1 x2 y2>` tags.
fn parse_linear_gradient_angles(svg: &str) -> HashMap<String, f32> {
    let mut map = HashMap::new();
    let mut cursor = svg;
    while let Some(start) = cursor.find("<linearGradient") {
        let after = &cursor[start + 15..];
        let Some(end) = after.find('>') else {
            break;
        };
        let attrs = &after[..end];
        cursor = &after[end + 1..];

        if let Some(id) = extract_attr(attrs, "id") {
            let x1 = extract_attr(attrs, "x1").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
            let y1 = extract_attr(attrs, "y1").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
            let x2 = extract_attr(attrs, "x2").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
            let y2 = extract_attr(attrs, "y2").and_then(|v| v.parse::<f32>().ok()).unwrap_or(1.0);
            let dx = x2 - x1;
            let dy = y2 - y1;
            let angle = if dx.abs() < 1e-4 && dy.abs() < 1e-4 {
                DEFAULT_GRADIENT_ANGLE_DEG
            } else {
                dx.atan2(-dy).to_degrees().rem_euclid(360.0)
            };
            map.insert(id.to_string(), angle);
        }
    }
    map
}

/// Classifies a `<path>` attribute slice into its semantic `BuddyPathPaint`.
fn classify_path_paint(
    attrs: &str,
    gradients: &HashMap<String, f32>,
) -> Result<BuddyPathPaint, String> {
    let fill = extract_attr(attrs, "fill");
    let stroke = extract_attr(attrs, "stroke");
    let opacity = extract_attr(attrs, "opacity").and_then(|v| v.parse::<f32>().ok());
    let stroke_width = extract_attr(attrs, "stroke-width")
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(2.5);

    if let Some(fill_val) = fill {
        if let Some(id) = fill_val
            .strip_prefix("url(#")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let angle_deg = gradients
                .get(id)
                .copied()
                .unwrap_or(DEFAULT_GRADIENT_ANGLE_DEG);
            return Ok(BuddyPathPaint::BodyFill { angle_deg });
        }
        if fill_val.eq_ignore_ascii_case("white") || fill_val.eq_ignore_ascii_case("#ffffff") {
            if let Some(alpha) = opacity {
                return Ok(BuddyPathPaint::SpecularHighlight {
                    opacity: alpha.clamp(0.0, 1.0),
                });
            }
            return Ok(BuddyPathPaint::EyeFill);
        }
    }

    if let Some(stroke_val) = stroke {
        if stroke_val.eq_ignore_ascii_case("white") || stroke_val.eq_ignore_ascii_case("#ffffff") {
            return Ok(BuddyPathPaint::MouthStroke {
                width_vb: stroke_width,
            });
        }
        return Ok(BuddyPathPaint::BodyStroke {
            width_vb: stroke_width,
        });
    }

    Err(format!("unsupported buddy SVG path paint attributes: {attrs}"))
}

/// Extracts a double-quoted XML attribute value by exact attribute name.
fn extract_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0usize;
    while i + name_bytes.len() + 2 <= bytes.len() {
        if &bytes[i..i + name_bytes.len()] == name_bytes
            && bytes[i + name_bytes.len()] == b'='
            && bytes[i + name_bytes.len() + 1] == b'"'
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            let val_start = i + name_bytes.len() + 2;
            let rest = &attrs[val_start..];
            let val_end = rest.find('"')?;
            return Some(&rest[..val_end]);
        }
        i += 1;
    }
    None
}

/// Parses an SVG `d` path string containing absolute `M`, `L`, `H`, `V`, `C`, `Z` commands.
fn parse_svg_path_d(d: &str) -> Result<Vec<SvgPathCmd>, String> {
    let bytes = d.as_bytes();
    let mut pos = 0usize;
    let mut cmds = Vec::new();
    let mut active_cmd: Option<u8> = None;
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut sx = 0.0f32;
    let mut sy = 0.0f32;

    while pos < bytes.len() {
        skip_separators(bytes, &mut pos);
        if pos >= bytes.len() {
            break;
        }
        let b = bytes[pos];
        if b.is_ascii_alphabetic() {
            active_cmd = Some(b);
            pos += 1;
            if b == b'Z' || b == b'z' {
                cmds.push(SvgPathCmd::Close);
                cx = sx;
                cy = sy;
                active_cmd = None;
            }
            continue;
        }

        let cmd = active_cmd.ok_or_else(|| format!("unexpected coordinate before command in '{d}'"))?;
        match cmd {
            b'M' => {
                let x = parse_f32_token(d, &mut pos)?;
                let y = parse_f32_token(d, &mut pos)?;
                cmds.push(SvgPathCmd::MoveTo(x, y));
                cx = x;
                cy = y;
                sx = x;
                sy = y;
                active_cmd = Some(b'L');
            }
            b'L' => {
                let x = parse_f32_token(d, &mut pos)?;
                let y = parse_f32_token(d, &mut pos)?;
                cmds.push(SvgPathCmd::LineTo(x, y));
                cx = x;
                cy = y;
            }
            b'H' => {
                let x = parse_f32_token(d, &mut pos)?;
                cmds.push(SvgPathCmd::LineTo(x, cy));
                cx = x;
            }
            b'V' => {
                let y = parse_f32_token(d, &mut pos)?;
                cmds.push(SvgPathCmd::LineTo(cx, y));
                cy = y;
            }
            b'C' => {
                let x1 = parse_f32_token(d, &mut pos)?;
                let y1 = parse_f32_token(d, &mut pos)?;
                let x2 = parse_f32_token(d, &mut pos)?;
                let y2 = parse_f32_token(d, &mut pos)?;
                let x = parse_f32_token(d, &mut pos)?;
                let y = parse_f32_token(d, &mut pos)?;
                cmds.push(SvgPathCmd::CubicTo {
                    c1: (x1, y1),
                    c2: (x2, y2),
                    to: (x, y),
                });
                cx = x;
                cy = y;
            }
            other => {
                return Err(format!(
                    "unsupported SVG path command '{}'",
                    char::from(other)
                ));
            }
        }
    }

    Ok(cmds)
}

/// Advances `pos` past ASCII whitespace and commas.
fn skip_separators(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && (bytes[*pos].is_ascii_whitespace() || bytes[*pos] == b',') {
        *pos += 1;
    }
}

/// Parses one signed decimal float token from `d` starting at `*pos`.
fn parse_f32_token(d: &str, pos: &mut usize) -> Result<f32, String> {
    let bytes = d.as_bytes();
    skip_separators(bytes, pos);
    let start = *pos;
    if *pos < bytes.len() && (bytes[*pos] == b'-' || bytes[*pos] == b'+') {
        *pos += 1;
    }
    let mut saw_dot = false;
    while *pos < bytes.len() {
        let ch = bytes[*pos];
        if ch.is_ascii_digit() {
            *pos += 1;
        } else if ch == b'.' && !saw_dot {
            saw_dot = true;
            *pos += 1;
        } else {
            break;
        }
    }
    if *pos == start {
        return Err(format!("expected float at byte {start} in SVG path"));
    }
    d[start..*pos]
        .parse::<f32>()
        .map_err(|err| format!("invalid float '{}' in SVG path: {err}", &d[start..*pos]))
}

/// Computes the vertical midpoint of all endpoint Y coordinates in `commands`.
fn compute_commands_center_y(commands: &[SvgPathCmd]) -> f32 {
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &cmd in commands {
        let y = match cmd {
            SvgPathCmd::MoveTo(_, y) | SvgPathCmd::LineTo(_, y) | SvgPathCmd::CubicTo { to: (_, y), .. } => y,
            SvgPathCmd::Close => continue,
        };
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    if min_y.is_finite() && max_y.is_finite() {
        (min_y + max_y) * 0.5
    } else {
        BUDDY_VECTOR_VIEWBOX * 0.5
    }
}

/// Scales an RGB triplet by `scale`, clamped to `0..=255`.
#[inline]
fn scale_rgb(rgb: [u8; 3], scale: f32) -> [u8; 3] {
    [
        (f32::from(rgb[0]) * scale).round().clamp(0.0, 255.0) as u8,
        (f32::from(rgb[1]) * scale).round().clamp(0.0, 255.0) as u8,
        (f32::from(rgb[2]) * scale).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Linearly blends an RGB triplet toward `#FFFFFF` by `weight`.
#[inline]
fn blend_toward_white(rgb: [u8; 3], weight: f32) -> [u8; 3] {
    let w = weight.clamp(0.0, 1.0);
    [
        (f32::from(rgb[0]) + (255.0 - f32::from(rgb[0])) * w)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(rgb[1]) + (255.0 - f32::from(rgb[1])) * w)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(rgb[2]) + (255.0 - f32::from(rgb[2])) * w)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

/// Converts an `[r, g, b]` triplet and normalized alpha into GPUI `Hsla`.
#[inline]
fn rgb_to_hsla(rgb: [u8; 3], alpha: f32) -> Hsla {
    let hex = (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2]);
    let alpha_u8 = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    rgba((hex << 8) | alpha_u8).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use owo_mux_core::ThemePreset;

    #[test]
    fn all_16_figma_page_17_2_buddies_parse_into_valid_44x44_vector_geometry() -> Result<(), String> {
        let mut signatures = std::collections::HashSet::new();
        for buddy in StandardBuddy::ALL {
            let art = buddy_vector_art(buddy)
                .map_err(|err| format!("{buddy:?} SVG failed to parse: {err}"))?;
            assert!(
                art.paths.len() >= 5,
                "{buddy:?} expected at least 5 vector paths, got {}",
                art.paths.len()
            );
            let has_body_fill = art
                .paths
                .iter()
                .any(|p| matches!(p.paint, BuddyPathPaint::BodyFill { .. }));
            let has_specular = art
                .paths
                .iter()
                .any(|p| matches!(p.paint, BuddyPathPaint::SpecularHighlight { .. }));
            let eye_count = art
                .paths
                .iter()
                .filter(|p| matches!(p.paint, BuddyPathPaint::EyeFill))
                .count();
            assert!(has_body_fill, "{buddy:?} missing anodized BodyFill path");
            assert!(has_specular, "{buddy:?} missing 0.22 specular highlight path");
            assert!(eye_count >= 2, "{buddy:?} expected at least 2 warm-white EyeFill paths");

            for path in &art.paths {
                for &cmd in &path.commands {
                    let coords: &[(f32, f32)] = match cmd {
                        SvgPathCmd::MoveTo(x, y) | SvgPathCmd::LineTo(x, y) => &[(x, y)],
                        SvgPathCmd::CubicTo { c1, c2, to } => &[c1, c2, to],
                        SvgPathCmd::Close => &[],
                    };
                    for &(x, y) in coords {
                        assert!(
                            (-4.0..=BUDDY_VECTOR_VIEWBOX + 4.0).contains(&x)
                                && (-4.0..=BUDDY_VECTOR_VIEWBOX + 4.0).contains(&y),
                            "{buddy:?} coordinate ({x}, {y}) outside canonical 44x44 viewBox"
                        );
                    }
                }
            }
            signatures.insert(format!("{:?}", art.paths));
        }
        assert_eq!(
            signatures.len(),
            StandardBuddy::ALL.len(),
            "all 16 Vector Buddies must have unique vector silhouettes"
        );
        Ok(())
    }

    #[test]
    fn anodized_palette_adapts_across_all_9_themes_with_warm_white_eyes() {
        let owo_brass = ThemeColors::from_preset(ThemePreset::OwoBrass);
        let slate_light = ThemeColors::from_preset(ThemePreset::SlateLight);

        for buddy in StandardBuddy::ALL {
            let brass_pal = anodized_buddy_palette(buddy, BuddyPose::Typing, &owo_brass);
            let light_pal = anodized_buddy_palette(buddy, BuddyPose::Typing, &slate_light);
            assert_ne!(
                brass_pal.base_rgb, light_pal.base_rgb,
                "{buddy:?} must adapt base color between OwoBrass and SlateLight"
            );

            for preset in ThemePreset::ALL {
                let colors = ThemeColors::from_preset(preset);
                let active = anodized_buddy_palette(buddy, BuddyPose::Typing, &colors);
                let snooze = anodized_buddy_palette(buddy, BuddyPose::Snoozing, &colors);
                assert_eq!(active.base_rgb, buddy.theme_body_rgb(&colors));
                assert_eq!(active.eye_rgb, [0xFF, 0xFF, 0xFF]);
                assert_eq!(snooze.eye_rgb, OWO_WARM_WHITE_SOFT_RGB);
                assert!(snooze.specular_scale < active.specular_scale);
            }
        }
    }
}
