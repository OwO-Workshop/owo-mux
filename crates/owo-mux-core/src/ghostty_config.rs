use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::settings::{
    DEFAULT_TERMINAL_FONT_SIZE_PX, MAX_TERMINAL_FONT_SIZE_PX, MIN_TERMINAL_FONT_SIZE_PX,
    clamp_terminal_font_size_px,
};
use crate::terminal_settings::{
    ANSI_PALETTE_LEN, DEFAULT_CURSOR_OPACITY_PERCENT, DEFAULT_MINIMUM_CONTRAST_TENTHS,
    DEFAULT_SCROLLBACK_LIMIT_BYTES, DEFAULT_TERMINAL_FONT_FAMILY,
    DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT, DEFAULT_TERMINAL_PADDING_X_PX,
    DEFAULT_TERMINAL_PADDING_Y_PX, MAX_TERMINAL_FONT_FEATURES, TerminalClipboardWritePolicy,
    TerminalCursorStyle, TerminalPalettePreset, TerminalSettingsUpdate,
    clamp_cursor_opacity_percent, clamp_line_height_percent, clamp_minimum_contrast_tenths,
    clamp_scrollback_limit_bytes, clamp_terminal_padding_px, parse_font_feature_spec,
    sanitize_font_features, validate_font_family,
};
use crate::theme::parse_hex_rgb_color;

/// Maximum byte size read from a Ghostty configuration file (256 KiB bounds untrusted file memory).
pub const MAX_GHOSTTY_CONFIG_BYTES: usize = 256 * 1024;
/// XDG relative path under `$HOME` checked first when discovering a Ghostty config file.
pub const DEFAULT_GHOSTTY_XDG_RELATIVE_PATH: &str = ".config/ghostty/config";
/// macOS Application Support relative path under `$HOME` checked second when discovering Ghostty config.
pub const DEFAULT_GHOSTTY_MACOS_RELATIVE_PATH: &str =
    "Library/Application Support/com.mitchellh.ghostty/config";

/// Summary of applied keys, unsupported ignored keys, and parse warnings from a Ghostty config import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GhosttyImportReport {
    /// Deduplicated Ghostty config keys successfully translated into `TerminalSettingsUpdate`.
    pub applied_keys: Vec<String>,
    /// Deduplicated Ghostty config keys not mapped by OwO Mux and safely ignored.
    pub ignored_keys: Vec<String>,
    /// Human-readable warnings for malformed lines, invalid values, or partial translations.
    pub warnings: Vec<String>,
}

/// Typed errors returned while safely loading a Ghostty configuration file from disk (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhosttyConfigError {
    /// Target path is a symbolic link and was rejected to prevent symlink traversal.
    SymlinkRejected(PathBuf),
    /// Target path exists but is not a regular file (e.g. directory, FIFO, or device node).
    NotRegularFile(PathBuf),
    /// File exceeded `MAX_GHOSTTY_CONFIG_BYTES`.
    TooLarge { path: PathBuf, max_bytes: usize },
    /// File bytes were not valid UTF-8.
    InvalidUtf8(PathBuf),
    /// Underlying filesystem I/O failure.
    Io { context: String, message: String },
}

impl GhosttyConfigError {
    /// Constructs an `Io` error carrying operation context and OS error text.
    fn io(context: impl Into<String>, err: &std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for GhosttyConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SymlinkRejected(path) => {
                write!(
                    f,
                    "refusing to read symlinked Ghostty config: {}",
                    path.display()
                )
            }
            Self::NotRegularFile(path) => {
                write!(
                    f,
                    "Ghostty config path is not a regular file: {}",
                    path.display()
                )
            }
            Self::TooLarge { path, max_bytes } => write!(
                f,
                "Ghostty config exceeds {} byte limit: {}",
                max_bytes,
                path.display()
            ),
            Self::InvalidUtf8(path) => {
                write!(f, "Ghostty config is not valid UTF-8: {}", path.display())
            }
            Self::Io { context, message } => {
                write!(f, "Ghostty config I/O failed ({context}): {message}")
            }
        }
    }
}

impl std::error::Error for GhosttyConfigError {}

/// Returns the ordered default Ghostty configuration file paths under `home` on macOS.
pub fn default_ghostty_config_paths(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(DEFAULT_GHOSTTY_XDG_RELATIVE_PATH),
        home.join(DEFAULT_GHOSTTY_MACOS_RELATIVE_PATH),
    ]
}

/// Safely reads and parses a Ghostty configuration file from `path`.
///
/// Rejects symlinks and non-regular files before and after opening, and caps reads at `MAX_GHOSTTY_CONFIG_BYTES`.
pub fn load_ghostty_config_file(
    path: &Path,
) -> Result<(TerminalSettingsUpdate, GhosttyImportReport), GhosttyConfigError> {
    let link_meta = fs::symlink_metadata(path)
        .map_err(|err| GhosttyConfigError::io(format!("stat {}", path.display()), &err))?;
    if link_meta.file_type().is_symlink() {
        return Err(GhosttyConfigError::SymlinkRejected(path.to_path_buf()));
    }
    if !link_meta.file_type().is_file() {
        return Err(GhosttyConfigError::NotRegularFile(path.to_path_buf()));
    }

    let file = File::open(path)
        .map_err(|err| GhosttyConfigError::io(format!("open {}", path.display()), &err))?;
    let opened_meta = file
        .metadata()
        .map_err(|err| GhosttyConfigError::io(format!("fstat {}", path.display()), &err))?;
    if !opened_meta.file_type().is_file() {
        return Err(GhosttyConfigError::NotRegularFile(path.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if link_meta.dev() != opened_meta.dev() || link_meta.ino() != opened_meta.ino() {
            return Err(GhosttyConfigError::SymlinkRejected(path.to_path_buf()));
        }
    }

    let mut buffer = Vec::new();
    let max_read = u64::try_from(MAX_GHOSTTY_CONFIG_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    file.take(max_read)
        .read_to_end(&mut buffer)
        .map_err(|err| GhosttyConfigError::io(format!("read {}", path.display()), &err))?;
    if buffer.len() > MAX_GHOSTTY_CONFIG_BYTES {
        return Err(GhosttyConfigError::TooLarge {
            path: path.to_path_buf(),
            max_bytes: MAX_GHOSTTY_CONFIG_BYTES,
        });
    }

    let content = String::from_utf8(buffer)
        .map_err(|_| GhosttyConfigError::InvalidUtf8(path.to_path_buf()))?;
    Ok(parse_ghostty_config(&content))
}

/// Parses raw Ghostty `config` text into a `TerminalSettingsUpdate` and an import report.
pub fn parse_ghostty_config(content: &str) -> (TerminalSettingsUpdate, GhosttyImportReport) {
    let mut update = TerminalSettingsUpdate::default();
    let mut report = GhosttyImportReport::default();
    let mut primary_font_family_set = false;
    let mut accumulated_font_features: Vec<(String, u32)> = Vec::new();
    let mut font_features_touched = false;
    let mut pending_cell_height_px: Option<i32> = None;

    for (line_idx, raw_line) in content.lines().enumerate() {
        let line_no = line_idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            report
                .warnings
                .push(format!("line {line_no}: expected `key = value` syntax"));
            continue;
        };

        let key = raw_key.trim().to_ascii_lowercase();
        if key.is_empty() {
            report
                .warnings
                .push(format!("line {line_no}: empty configuration key"));
            continue;
        }

        let value = match unquote_ghostty_value(raw_val.trim()) {
            Ok(unquoted) => unquoted,
            Err(reason) => {
                report.warnings.push(format!(
                    "line {line_no}: invalid value for `{key}`: {reason}"
                ));
                continue;
            }
        };

        match key.as_str() {
            "font-family" => {
                if value.is_empty() {
                    update.font_family = Some(DEFAULT_TERMINAL_FONT_FAMILY.to_string());
                    primary_font_family_set = false;
                    push_unique(&mut report.applied_keys, &key);
                } else if !primary_font_family_set {
                    match validate_font_family(&value) {
                        Ok(valid) => {
                            update.font_family = Some(valid);
                            primary_font_family_set = true;
                            push_unique(&mut report.applied_keys, &key);
                        }
                        Err(err) => {
                            report
                                .warnings
                                .push(format!("line {line_no}: invalid `font-family`: {err}"));
                        }
                    }
                }
            }
            "font-size" => {
                if value.is_empty() {
                    update.font_size_px = Some(DEFAULT_TERMINAL_FONT_SIZE_PX);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(px) = parse_finite_f64(&value) {
                    let clamped = px.round().clamp(
                        f64::from(MIN_TERMINAL_FONT_SIZE_PX),
                        f64::from(MAX_TERMINAL_FONT_SIZE_PX),
                    ) as u8;
                    update.font_size_px = Some(clamp_terminal_font_size_px(clamped));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `font-size` `{value}` (expected number)"
                    ));
                }
            }
            "font-feature" => {
                if value.is_empty() {
                    accumulated_font_features.clear();
                    font_features_touched = true;
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    let mut parsed_any = false;
                    for item in value.split(',') {
                        let item_trimmed = item.trim();
                        if item_trimmed.is_empty() {
                            continue;
                        }
                        match parse_font_feature_spec(item_trimmed) {
                            Ok(spec) => {
                                accumulated_font_features.push(spec);
                                parsed_any = true;
                            }
                            Err(err) => {
                                report
                                    .warnings
                                    .push(format!("line {line_no}: invalid `font-feature`: {err}"));
                            }
                        }
                    }
                    if parsed_any {
                        font_features_touched = true;
                        push_unique(&mut report.applied_keys, &key);
                    }
                }
            }
            "adjust-cell-height" => {
                if value.is_empty() {
                    pending_cell_height_px = None;
                    update.line_height_percent = Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(pct_raw) = value.trim().strip_suffix('%') {
                    if let Some(delta_pct) = parse_finite_f64(pct_raw) {
                        let adjusted = f64::from(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT)
                            * (1.0 + delta_pct / 100.0);
                        let rounded = adjusted.round().clamp(100.0, 200.0) as u16;
                        pending_cell_height_px = None;
                        update.line_height_percent = Some(clamp_line_height_percent(rounded));
                        push_unique(&mut report.applied_keys, &key);
                    } else {
                        report.warnings.push(format!(
                            "line {line_no}: invalid `adjust-cell-height` `{value}` (expected integer px or percentage)"
                        ));
                    }
                } else if let Ok(delta_px) = value.trim().parse::<i32>() {
                    pending_cell_height_px = Some(delta_px);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `adjust-cell-height` `{value}` (expected integer px or percentage)"
                    ));
                }
            }
            "theme" => {
                if value.is_empty() {
                    update.ansi_palette_preset = Some(TerminalPalettePreset::ThemeDefault);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    let resolved_name = extract_ghostty_theme_name(&value);
                    match TerminalPalettePreset::parse(resolved_name) {
                        Ok(preset) => {
                            update.ansi_palette_preset = Some(preset);
                            push_unique(&mut report.applied_keys, &key);
                        }
                        Err(_) => {
                            report.warnings.push(format!(
                                "line {line_no}: unrecognized Ghostty `theme` `{value}` (not a built-in palette)"
                            ));
                        }
                    }
                }
            }
            "palette" => {
                if value.is_empty() {
                    update.clear_ansi_palette_overrides = true;
                    update.ansi_palette_overrides = [None; ANSI_PALETTE_LEN];
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some((idx, rgb)) = parse_ghostty_palette_entry(&value) {
                    update.ansi_palette_overrides[idx] = Some(Some(rgb));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `palette` `{value}` (expected 0..15=#RRGGBB)"
                    ));
                }
            }
            "background" => apply_optional_hex_key(
                &key,
                &value,
                line_no,
                &mut update.background_color,
                &mut report,
            ),
            "foreground" => apply_optional_hex_key(
                &key,
                &value,
                line_no,
                &mut update.foreground_color,
                &mut report,
            ),
            "selection-background" => apply_optional_hex_key(
                &key,
                &value,
                line_no,
                &mut update.selection_background,
                &mut report,
            ),
            "selection-foreground" => apply_optional_hex_key(
                &key,
                &value,
                line_no,
                &mut update.selection_foreground,
                &mut report,
            ),
            "bold-is-bright" => {
                if value.is_empty() {
                    update.bold_is_bright = Some(false);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(flag) = parse_ghostty_bool(&value) {
                    update.bold_is_bright = Some(flag);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `bold-is-bright` `{value}` (expected true or false)"
                    ));
                }
            }
            "minimum-contrast" => {
                if value.is_empty() {
                    update.minimum_contrast_tenths = Some(DEFAULT_MINIMUM_CONTRAST_TENTHS);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(ratio) = parse_finite_f64(&value)
                    && ratio >= 0.0
                {
                    let tenths = (ratio * 10.0).round().clamp(10.0, 210.0) as u16;
                    update.minimum_contrast_tenths = Some(clamp_minimum_contrast_tenths(tenths));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `minimum-contrast` `{value}` (expected 1.0..=21.0)"
                    ));
                }
            }
            "cursor-style" => {
                if value.is_empty() {
                    update.cursor_style = Some(TerminalCursorStyle::Block);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Ok(style) = TerminalCursorStyle::parse(&value) {
                    update.cursor_style = Some(style);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `cursor-style` `{value}` (expected block, bar, underline, or block_hollow)"
                    ));
                }
            }
            "cursor-style-blink" => {
                if value.is_empty() {
                    update.cursor_blink = Some(None);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(flag) = parse_ghostty_bool(&value) {
                    update.cursor_blink = Some(Some(flag));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `cursor-style-blink` `{value}` (expected true, false, or empty)"
                    ));
                }
            }
            "cursor-color" => {
                apply_optional_hex_key(&key, &value, line_no, &mut update.cursor_color, &mut report)
            }
            "cursor-text" => apply_optional_hex_key(
                &key,
                &value,
                line_no,
                &mut update.cursor_text_color,
                &mut report,
            ),
            "cursor-opacity" => {
                if value.is_empty() {
                    update.cursor_opacity_percent = Some(DEFAULT_CURSOR_OPACITY_PERCENT);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(opacity) = parse_finite_f64(&value)
                    && (0.0..=1.0).contains(&opacity)
                {
                    let pct = (opacity * 100.0).round() as u8;
                    update.cursor_opacity_percent = Some(clamp_cursor_opacity_percent(pct));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `cursor-opacity` `{value}` (expected 0.0..=1.0)"
                    ));
                }
            }
            "window-padding-x" => {
                if value.is_empty() {
                    update.padding_x_px = Some(DEFAULT_TERMINAL_PADDING_X_PX);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(px) = parse_ghostty_padding(&value) {
                    update.padding_x_px = Some(clamp_terminal_padding_px(px));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `window-padding-x` `{value}` (expected non-negative integer)"
                    ));
                }
            }
            "window-padding-y" => {
                if value.is_empty() {
                    update.padding_y_px = Some(DEFAULT_TERMINAL_PADDING_Y_PX);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(px) = parse_ghostty_padding(&value) {
                    update.padding_y_px = Some(clamp_terminal_padding_px(px));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `window-padding-y` `{value}` (expected non-negative integer)"
                    ));
                }
            }
            "scrollback-limit" => {
                if value.is_empty() {
                    update.scrollback_limit_bytes = Some(DEFAULT_SCROLLBACK_LIMIT_BYTES);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Ok(bytes) = value.parse::<usize>() {
                    update.scrollback_limit_bytes = Some(clamp_scrollback_limit_bytes(bytes));
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `scrollback-limit` `{value}` (expected unsigned byte count)"
                    ));
                }
            }
            "copy-on-select" => {
                if value.is_empty() {
                    update.copy_on_select = Some(false);
                    push_unique(&mut report.applied_keys, &key);
                } else if value.eq_ignore_ascii_case("clipboard") {
                    update.copy_on_select = Some(true);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(flag) = parse_ghostty_bool(&value) {
                    // Ghostty `true` copies to its private selection pasteboard only; OwO Mux has none, so only `clipboard` maps on.
                    update.copy_on_select = Some(false);
                    push_unique(&mut report.applied_keys, &key);
                    if flag {
                        report.warnings.push(format!(
                            "line {line_no}: `copy-on-select = true` copies to Ghostty's selection clipboard, which OwO Mux lacks; left off (use `clipboard` to copy to the system clipboard)"
                        ));
                    }
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `copy-on-select` `{value}` (expected true, false, or clipboard)"
                    ));
                }
            }
            "clipboard-paste-protection" => {
                if value.is_empty() {
                    update.clipboard_paste_protection = Some(true);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(flag) = parse_ghostty_bool(&value) {
                    update.clipboard_paste_protection = Some(flag);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `clipboard-paste-protection` `{value}` (expected true or false)"
                    ));
                }
            }
            "macos-option-as-alt" => {
                if value.is_empty()
                    || value.eq_ignore_ascii_case("left")
                    || value.eq_ignore_ascii_case("right")
                {
                    update.macos_option_as_alt = Some(true);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(flag) = parse_ghostty_bool(&value) {
                    update.macos_option_as_alt = Some(flag);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `macos-option-as-alt` `{value}` (expected true, false, left, or right)"
                    ));
                }
            }
            "mouse-hide-while-typing" => {
                if value.is_empty() {
                    update.mouse_hide_while_typing = Some(false);
                    push_unique(&mut report.applied_keys, &key);
                } else if let Some(flag) = parse_ghostty_bool(&value) {
                    update.mouse_hide_while_typing = Some(flag);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `mouse-hide-while-typing` `{value}` (expected true or false)"
                    ));
                }
            }
            "clipboard-write" => {
                if value.is_empty() {
                    update.clipboard_write_policy = Some(TerminalClipboardWritePolicy::Allow);
                    push_unique(&mut report.applied_keys, &key);
                } else if value.eq_ignore_ascii_case("ask") {
                    update.clipboard_write_policy = Some(TerminalClipboardWritePolicy::Deny);
                    report.warnings.push(format!(
                        "line {line_no}: `clipboard-write = ask` is not interactive in OwO Mux; mapped to deny"
                    ));
                    push_unique(&mut report.applied_keys, &key);
                } else if let Ok(policy) = TerminalClipboardWritePolicy::parse(&value) {
                    update.clipboard_write_policy = Some(policy);
                    push_unique(&mut report.applied_keys, &key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `clipboard-write` `{value}` (expected allow, deny, or ask)"
                    ));
                }
            }
            _ => {
                push_unique(&mut report.ignored_keys, &key);
            }
        }
    }

    if let Some(delta_px) = pending_cell_height_px {
        let base_font = update.font_size_px.unwrap_or(DEFAULT_TERMINAL_FONT_SIZE_PX);
        let font_px = f64::from(clamp_terminal_font_size_px(base_font));
        let delta_pct = (f64::from(delta_px) / font_px) * 100.0;
        let adjusted = (f64::from(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT) + delta_pct)
            .round()
            .clamp(100.0, 200.0) as u16;
        update.line_height_percent = Some(clamp_line_height_percent(adjusted));
    }

    if font_features_touched {
        let sanitized = sanitize_font_features(&accumulated_font_features);
        if accumulated_font_features.len() > MAX_TERMINAL_FONT_FEATURES
            && sanitized.len() == MAX_TERMINAL_FONT_FEATURES
        {
            report.warnings.push(format!(
                "truncated `font-feature` list to maximum of {MAX_TERMINAL_FONT_FEATURES} entries"
            ));
        }
        update.font_features = Some(sanitized);
    }

    (update, report)
}

/// Inserts `entry` into `list` only when not already present, preserving first-seen order.
fn push_unique(list: &mut Vec<String>, entry: &str) {
    if !list.iter().any(|existing| existing == entry) {
        list.push(entry.to_string());
    }
}

/// Unquotes a Ghostty config value, handling `"..."` double-quoted strings with `\"` and `\\` escapes.
fn unquote_ghostty_value(raw: &str) -> Result<String, &'static str> {
    if !raw.starts_with('"') {
        return Ok(raw.to_string());
    }
    let mut out = String::new();
    let mut chars = raw[1..].chars();
    let mut closed = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err("unterminated escape sequence in quoted string"),
            },
            '"' => {
                closed = true;
                break;
            }
            other => out.push(other),
        }
    }
    if !closed {
        return Err("unclosed double-quoted string");
    }
    if !chars.as_str().trim().is_empty() {
        return Err("unexpected trailing characters after closing quote");
    }
    Ok(out)
}

/// Parses a Ghostty boolean (`true`/`false`).
fn parse_ghostty_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Parses a finite `f64` from `raw`.
fn parse_finite_f64(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Parses an optional `#RRGGBB` / `RRGGBB` color key (or empty reset) into `target`.
fn apply_optional_hex_key(
    key: &str,
    value: &str,
    line_no: usize,
    target: &mut Option<Option<u32>>,
    report: &mut GhosttyImportReport,
) {
    if value.is_empty() {
        *target = Some(None);
        push_unique(&mut report.applied_keys, key);
    } else if let Some(rgb) = parse_hex_rgb_color(value) {
        *target = Some(Some(rgb));
        push_unique(&mut report.applied_keys, key);
    } else {
        report.warnings.push(format!(
            "line {line_no}: invalid `{key}` `{value}` (expected #RRGGBB)"
        ));
    }
}

/// Parses a Ghostty `palette = N=#RRGGBB` or `N=RRGGBB` entry for indices `0..=15`.
fn parse_ghostty_palette_entry(value: &str) -> Option<(usize, u32)> {
    let (idx_raw, color_raw) = value.split_once('=')?;
    let idx = idx_raw.trim().parse::<usize>().ok()?;
    if idx >= ANSI_PALETTE_LEN {
        return None;
    }
    let rgb = parse_hex_rgb_color(color_raw.trim())?;
    Some((idx, rgb))
}

/// Parses Ghostty `window-padding-x` / `window-padding-y` (`N` or `N,M`), validating all components.
fn parse_ghostty_padding(value: &str) -> Option<u16> {
    let mut parts = value.split(',');
    let first = parts.next()?.trim().parse::<u16>().ok()?;
    if let Some(second) = parts.next() {
        let _ = second.trim().parse::<u16>().ok()?;
        if parts.next().is_some() {
            return None;
        }
    }
    Some(first)
}

/// Extracts the effective Ghostty theme name, preferring `dark:<name>` when dual-mode syntax is used.
fn extract_ghostty_theme_name(value: &str) -> &str {
    let mut light_candidate: Option<&str> = None;
    let mut has_mode_prefix = false;
    for part in value.split(',') {
        let segment = part.trim();
        if let Some((prefix, name)) = segment.split_once(':') {
            let mode = prefix.trim();
            if mode.eq_ignore_ascii_case("dark") {
                return name.trim();
            }
            if mode.eq_ignore_ascii_case("light") {
                has_mode_prefix = true;
                light_candidate = Some(name.trim());
            }
        }
    }
    if has_mode_prefix && let Some(name) = light_candidate {
        return name;
    }
    value.trim()
}
