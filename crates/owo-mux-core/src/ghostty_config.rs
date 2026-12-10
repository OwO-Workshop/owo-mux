use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::blake3::blake3_hex;
use crate::settings::{
    DEFAULT_TERMINAL_FONT_SIZE_PX, MAX_TERMINAL_FONT_SIZE_PX, MIN_TERMINAL_FONT_SIZE_PX,
    clamp_terminal_font_size_px,
};
use crate::terminal_settings::{
    ANSI_PALETTE_LEN, DEFAULT_CELL_HEIGHT_ADJUST_PX, DEFAULT_CURSOR_OPACITY_PERCENT,
    DEFAULT_MINIMUM_CONTRAST_TENTHS, DEFAULT_MOUSE_SCROLL_MULTIPLIER,
    DEFAULT_SCROLLBACK_LIMIT_BYTES, DEFAULT_TERMINAL_FONT_FAMILY,
    DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT, DEFAULT_TERMINAL_PADDING_X_PX,
    DEFAULT_TERMINAL_PADDING_Y_PX, FULL_PALETTE_LEN, MAX_MOUSE_SCROLL_MULTIPLIER,
    MAX_TERMINAL_FONT_FEATURES, MIN_MOUSE_SCROLL_MULTIPLIER, TerminalClipboardWritePolicy,
    TerminalCursorStyle, TerminalPalettePreset, TerminalSettingsUpdate,
    clamp_cell_height_adjust_px, clamp_cursor_opacity_percent, clamp_line_height_percent,
    clamp_minimum_contrast_tenths, clamp_mouse_scroll_multiplier, clamp_scrollback_limit_bytes,
    clamp_terminal_padding_px, parse_font_feature_spec, sanitize_font_features,
    validate_font_family,
};
use crate::theme::parse_hex_rgb_color;

/// Maximum total bytes read across a Ghostty config and all included files (256 KiB).
pub const MAX_GHOSTTY_CONFIG_BYTES: usize = 256 * 1024;
/// Maximum nested `config-file` include depth (root = depth 0).
pub const MAX_INCLUDE_DEPTH: usize = 8;
/// Maximum number of `config-file` files included from a single root config.
pub const MAX_INCLUDED_FILES: usize = 16;
/// XDG relative path under `$HOME` checked first when discovering a Ghostty config file.
pub const DEFAULT_GHOSTTY_XDG_RELATIVE_PATH: &str = ".config/ghostty/config";
/// macOS Application Support relative path under `$HOME` checked second when discovering Ghostty config.
pub const DEFAULT_GHOSTTY_MACOS_RELATIVE_PATH: &str =
    "Library/Application Support/com.mitchellh.ghostty/config";

/// Loaded Ghostty configuration snapshot with watch paths and combined BLAKE3 digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhosttyConfigSnapshot {
    pub update: TerminalSettingsUpdate,
    pub report: GhosttyImportReport,
    /// Logical and canonical paths participating in this config (including optional `?` include paths).
    pub watch_paths: Vec<PathBuf>,
    /// Deterministic BLAKE3 hex digest over all resolved files and their bytes.
    pub combined_blake3: String,
}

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

/// Returns the first existing default Ghostty config path under `home` (including symlinks).
pub fn discover_default_ghostty_config_path(home: &Path) -> Option<PathBuf> {
    default_ghostty_config_paths(home)
        .into_iter()
        .find(|candidate| fs::symlink_metadata(candidate).is_ok())
}

/// Safely reads and parses a Ghostty configuration file from `path`, following read-only symlinks
/// and resolving `config-file` includes with cycle, depth, file-count, and total byte caps.
pub fn load_ghostty_config_file(
    path: &Path,
) -> Result<(TerminalSettingsUpdate, GhosttyImportReport), GhosttyConfigError> {
    let snapshot = load_ghostty_config_snapshot(path)?;
    Ok((snapshot.update, snapshot.report))
}

/// Loads a Ghostty config file and its `config-file` includes, returning the parsed update,
/// import report, watch paths, and combined BLAKE3 digest for live reload.
pub fn load_ghostty_config_snapshot(
    path: &Path,
) -> Result<GhosttyConfigSnapshot, GhosttyConfigError> {
    let mut parser = GhosttyParseState::default();
    let mut loader = GhosttyIncludeLoader::new();
    loader.load_file(path, 0, &mut parser)?;
    let (update, report) = parser.finish();
    let combined_blake3 = blake3_hex(&loader.hash_material);
    Ok(GhosttyConfigSnapshot {
        update,
        report,
        watch_paths: loader.watch_paths,
        combined_blake3,
    })
}

/// Parses raw Ghostty `config` text into a `TerminalSettingsUpdate` and an import report.
///
/// Never touches the filesystem: `config-file` directives in inline content are ignored with a warning.
pub fn parse_ghostty_config(content: &str) -> (TerminalSettingsUpdate, GhosttyImportReport) {
    let mut parser = GhosttyParseState::default();
    parser.parse_str(content, None);
    parser.finish()
}

#[cfg(unix)]
type FileIdentity = (u64, u64);
#[cfg(not(unix))]
type FileIdentity = PathBuf;

struct GhosttyIncludeLoader {
    active_stack: Vec<FileIdentity>,
    included_files: usize,
    total_bytes: usize,
    watch_paths: Vec<PathBuf>,
    hash_material: Vec<u8>,
}

impl GhosttyIncludeLoader {
    fn new() -> Self {
        Self {
            active_stack: Vec::new(),
            included_files: 0,
            total_bytes: 0,
            watch_paths: Vec::new(),
            hash_material: Vec::new(),
        }
    }

    fn record_watch_path(&mut self, path: &Path) {
        if !self.watch_paths.iter().any(|existing| existing == path) {
            self.watch_paths.push(path.to_path_buf());
        }
    }

    fn load_file(
        &mut self,
        logical_path: &Path,
        depth: usize,
        parser: &mut GhosttyParseState,
    ) -> Result<(), GhosttyConfigError> {
        self.record_watch_path(logical_path);
        let canonical = fs::canonicalize(logical_path)
            .map_err(|err| GhosttyConfigError::io(format!("canonicalize {}", logical_path.display()), &err))?;
        self.record_watch_path(&canonical);

        let file = File::open(&canonical)
            .map_err(|err| GhosttyConfigError::io(format!("open {}", canonical.display()), &err))?;
        let opened_meta = file
            .metadata()
            .map_err(|err| GhosttyConfigError::io(format!("fstat {}", canonical.display()), &err))?;
        if !opened_meta.file_type().is_file() {
            return Err(GhosttyConfigError::NotRegularFile(canonical));
        }

        #[cfg(unix)]
        let identity: FileIdentity = {
            use std::os::unix::fs::MetadataExt;
            (opened_meta.dev(), opened_meta.ino())
        };
        #[cfg(not(unix))]
        let identity: FileIdentity = canonical.clone();

        let remaining = MAX_GHOSTTY_CONFIG_BYTES.saturating_sub(self.total_bytes);
        let mut buffer = Vec::new();
        let max_read = u64::try_from(remaining.saturating_add(1)).unwrap_or(u64::MAX);
        file.take(max_read)
            .read_to_end(&mut buffer)
            .map_err(|err| GhosttyConfigError::io(format!("read {}", canonical.display()), &err))?;
        if buffer.len() > remaining {
            return Err(GhosttyConfigError::TooLarge {
                path: logical_path.to_path_buf(),
                max_bytes: MAX_GHOSTTY_CONFIG_BYTES,
            });
        }
        self.total_bytes = self.total_bytes.saturating_add(buffer.len());

        let content = String::from_utf8(buffer)
            .map_err(|_| GhosttyConfigError::InvalidUtf8(logical_path.to_path_buf()))?;

        self.hash_material
            .extend_from_slice(canonical.to_string_lossy().as_bytes());
        self.hash_material.push(0);
        self.hash_material
            .extend_from_slice(&(content.len() as u64).to_le_bytes());
        self.hash_material.extend_from_slice(content.as_bytes());
        self.hash_material.push(0);

        self.active_stack.push(identity);
        let ctx = IncludeContext {
            logical_parent: logical_path.parent().map(Path::to_path_buf),
            canonical_parent: canonical.parent().map(Path::to_path_buf),
            depth,
            loader: self,
        };
        parser.parse_str(&content, Some(ctx));
        self.active_stack.pop();
        Ok(())
    }

    fn resolve_include(
        &mut self,
        raw_value: &str,
        line_no: usize,
        logical_parent: Option<&Path>,
        canonical_parent: Option<&Path>,
        depth: usize,
        parser: &mut GhosttyParseState,
    ) {
        let trimmed = raw_value.trim();
        if trimmed.is_empty() {
            parser
                .report
                .warnings
                .push(format!("line {line_no}: empty `config-file` path"));
            return;
        }
        let (optional, raw_path) = match trimmed.strip_prefix('?') {
            Some(rest) => (true, rest.trim()),
            None => (false, trimmed),
        };
        if raw_path.is_empty() {
            parser
                .report
                .warnings
                .push(format!("line {line_no}: empty `config-file` path"));
            return;
        }
        if raw_path.contains('\0') {
            parser.report.warnings.push(format!(
                "line {line_no}: invalid `config-file` path containing NUL byte"
            ));
            return;
        }
        let target = resolve_include_path(raw_path, canonical_parent, logical_parent);
        self.record_watch_path(&target);

        if depth >= MAX_INCLUDE_DEPTH {
            parser.report.warnings.push(format!(
                "line {line_no}: `config-file` include depth limit ({MAX_INCLUDE_DEPTH}) exceeded for {}",
                target.display()
            ));
            return;
        }
        if self.included_files >= MAX_INCLUDED_FILES {
            parser.report.warnings.push(format!(
                "line {line_no}: `config-file` include count limit ({MAX_INCLUDED_FILES}) exceeded for {}",
                target.display()
            ));
            return;
        }

        let canonical = match fs::canonicalize(&target) {
            Ok(path) => path,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && optional => {
                push_unique(&mut parser.report.applied_keys, "config-file");
                return;
            }
            Err(err) => {
                parser.report.warnings.push(format!(
                    "line {line_no}: failed to resolve `config-file` `{raw_path}`: {err}"
                ));
                return;
            }
        };

        let meta = match fs::metadata(&canonical) {
            Ok(m) => m,
            Err(err) => {
                parser.report.warnings.push(format!(
                    "line {line_no}: failed to stat `config-file` {}: {err}",
                    canonical.display()
                ));
                return;
            }
        };
        if !meta.file_type().is_file() {
            parser.report.warnings.push(format!(
                "line {line_no}: `config-file` is not a regular file: {}",
                canonical.display()
            ));
            return;
        }

        #[cfg(unix)]
        let identity: FileIdentity = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let identity: FileIdentity = canonical.clone();

        if self.active_stack.contains(&identity) {
            parser.report.warnings.push(format!(
                "line {line_no}: cyclic `config-file` include detected for {}",
                canonical.display()
            ));
            return;
        }

        self.included_files += 1;
        push_unique(&mut parser.report.applied_keys, "config-file");
        if let Err(err) = self.load_file(&target, depth + 1, parser) {
            parser.report.warnings.push(format!(
                "line {line_no}: failed to load `config-file` `{raw_path}`: {err}"
            ));
        }
    }
}

struct IncludeContext<'a> {
    logical_parent: Option<PathBuf>,
    canonical_parent: Option<PathBuf>,
    depth: usize,
    loader: &'a mut GhosttyIncludeLoader,
}

fn resolve_include_path(
    raw_path: &str,
    canonical_parent: Option<&Path>,
    logical_parent: Option<&Path>,
) -> PathBuf {
    if let Some(rest) = raw_path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    let path = Path::new(raw_path);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    if let Some(parent) = canonical_parent {
        let candidate = parent.join(path);
        if fs::symlink_metadata(&candidate).is_ok() {
            return candidate;
        }
    }
    if let Some(parent) = logical_parent {
        let candidate = parent.join(path);
        if fs::symlink_metadata(&candidate).is_ok() {
            return candidate;
        }
    }
    if let Some(parent) = canonical_parent.or(logical_parent) {
        parent.join(path)
    } else {
        path.to_path_buf()
    }
}

#[derive(Default)]
struct GhosttyParseState {
    update: TerminalSettingsUpdate,
    report: GhosttyImportReport,
    primary_font_family_set: bool,
    accumulated_font_features: Vec<(String, u32)>,
    font_features_touched: bool,
}

impl GhosttyParseState {
    fn parse_str(&mut self, content: &str, mut include_ctx: Option<IncludeContext<'_>>) {
        for (line_idx, raw_line) in content.lines().enumerate() {
            let line_no = line_idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                self.report
                    .warnings
                    .push(format!("line {line_no}: expected `key = value` syntax"));
                continue;
            };

            let key = raw_key.trim().to_ascii_lowercase();
            if key.is_empty() {
                self.report
                    .warnings
                    .push(format!("line {line_no}: empty configuration key"));
                continue;
            }

            let value = match unquote_ghostty_value(raw_val.trim()) {
                Ok(unquoted) => unquoted,
                Err(reason) => {
                    self.report.warnings.push(format!(
                        "line {line_no}: invalid value for `{key}`: {reason}"
                    ));
                    continue;
                }
            };

            if key == "config-file" {
                if let Some(ctx) = include_ctx.as_mut() {
                    ctx.loader.resolve_include(
                        &value,
                        line_no,
                        ctx.logical_parent.as_deref(),
                        ctx.canonical_parent.as_deref(),
                        ctx.depth,
                        self,
                    );
                } else {
                    self.report.warnings.push(format!(
                        "line {line_no}: ignoring `config-file` in inline config (only resolved when loading from disk)"
                    ));
                }
                continue;
            }

            self.apply_key_value(&key, &value, line_no);
        }
    }

    fn apply_key_value(&mut self, key: &str, value: &str, line_no: usize) {
        let update = &mut self.update;
        let report = &mut self.report;
        let primary_font_family_set = &mut self.primary_font_family_set;
        let accumulated_font_features = &mut self.accumulated_font_features;
        let font_features_touched = &mut self.font_features_touched;

        match key {
            "font-family" => {
                if value.is_empty() {
                    update.font_family = Some(DEFAULT_TERMINAL_FONT_FAMILY.to_string());
                    *primary_font_family_set = false;
                    push_unique(&mut report.applied_keys, key);
                } else if !*primary_font_family_set {
                    match validate_font_family(value) {
                        Ok(valid) => {
                            update.font_family = Some(valid);
                            *primary_font_family_set = true;
                            push_unique(&mut report.applied_keys, key);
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
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(px) = parse_finite_f64(value) {
                    let clamped = px.round().clamp(
                        f64::from(MIN_TERMINAL_FONT_SIZE_PX),
                        f64::from(MAX_TERMINAL_FONT_SIZE_PX),
                    ) as u8;
                    update.font_size_px = Some(clamp_terminal_font_size_px(clamped));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `font-size` `{value}` (expected number)"
                    ));
                }
            }
            "font-feature" => {
                if value.is_empty() {
                    accumulated_font_features.clear();
                    *font_features_touched = true;
                    push_unique(&mut report.applied_keys, key);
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
                        *font_features_touched = true;
                        push_unique(&mut report.applied_keys, key);
                    }
                }
            }
            "adjust-cell-height" => {
                if value.is_empty() {
                    update.line_height_percent = Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT);
                    update.cell_height_adjust_px = Some(DEFAULT_CELL_HEIGHT_ADJUST_PX);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(pct_raw) = value.trim().strip_suffix('%') {
                    if let Some(delta_pct) = parse_finite_f64(pct_raw) {
                        let adjusted = (f64::from(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT) + delta_pct)
                            .round()
                            .clamp(100.0, 200.0) as u16;
                        update.line_height_percent = Some(clamp_line_height_percent(adjusted));
                        update.cell_height_adjust_px = Some(DEFAULT_CELL_HEIGHT_ADJUST_PX);
                        push_unique(&mut report.applied_keys, key);
                    } else {
                        report.warnings.push(format!(
                            "line {line_no}: invalid `adjust-cell-height` `{value}` (expected integer px or percentage)"
                        ));
                    }
                } else if let Ok(delta_px) = value.trim().parse::<i32>() {
                    let clamped_i16 =
                        delta_px.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                    update.line_height_percent = Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT);
                    update.cell_height_adjust_px = Some(clamp_cell_height_adjust_px(clamped_i16));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `adjust-cell-height` `{value}` (expected integer px or percentage)"
                    ));
                }
            }
            "theme" => {
                if value.is_empty() {
                    update.ansi_palette_preset = Some(TerminalPalettePreset::ThemeDefault);
                    push_unique(&mut report.applied_keys, key);
                } else {
                    let resolved_name = extract_ghostty_theme_name(value);
                    match TerminalPalettePreset::parse(resolved_name) {
                        Ok(preset) => {
                            update.ansi_palette_preset = Some(preset);
                            push_unique(&mut report.applied_keys, key);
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
                    update.extended_palette_overrides.clear();
                    push_unique(&mut report.applied_keys, key);
                } else if let Some((idx, rgb)) = parse_ghostty_palette_entry(value) {
                    if idx < ANSI_PALETTE_LEN {
                        update.ansi_palette_overrides[idx] = Some(Some(rgb));
                    } else {
                        update
                            .extended_palette_overrides
                            .insert(idx as u8, Some(rgb));
                    }
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `palette` `{value}` (expected 0..255=#RRGGBB)"
                    ));
                }
            }
            "background" => {
                apply_optional_hex_key(key, value, line_no, &mut update.background_color, report)
            }
            "foreground" => {
                apply_optional_hex_key(key, value, line_no, &mut update.foreground_color, report)
            }
            "selection-background" => apply_optional_hex_key(
                key,
                value,
                line_no,
                &mut update.selection_background,
                report,
            ),
            "selection-foreground" => apply_optional_hex_key(
                key,
                value,
                line_no,
                &mut update.selection_foreground,
                report,
            ),
            "bold-is-bright" => {
                if value.is_empty() {
                    update.bold_is_bright = Some(false);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(flag) = parse_ghostty_bool(value) {
                    update.bold_is_bright = Some(flag);
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `bold-is-bright` `{value}` (expected true or false)"
                    ));
                }
            }
            "minimum-contrast" => {
                if value.is_empty() {
                    update.minimum_contrast_tenths = Some(DEFAULT_MINIMUM_CONTRAST_TENTHS);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(ratio) = parse_finite_f64(value)
                    && ratio >= 0.0
                {
                    let tenths = (ratio * 10.0).round().clamp(10.0, 210.0) as u16;
                    update.minimum_contrast_tenths = Some(clamp_minimum_contrast_tenths(tenths));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `minimum-contrast` `{value}` (expected 1.0..=21.0)"
                    ));
                }
            }
            "cursor-style" => {
                if value.is_empty() {
                    update.cursor_style = Some(TerminalCursorStyle::Block);
                    push_unique(&mut report.applied_keys, key);
                } else if let Ok(style) = TerminalCursorStyle::parse(value) {
                    update.cursor_style = Some(style);
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `cursor-style` `{value}` (expected block, bar, underline, or block_hollow)"
                    ));
                }
            }
            "cursor-style-blink" => {
                if value.is_empty() {
                    update.cursor_blink = Some(None);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(flag) = parse_ghostty_bool(value) {
                    update.cursor_blink = Some(Some(flag));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `cursor-style-blink` `{value}` (expected true, false, or empty)"
                    ));
                }
            }
            "cursor-color" => {
                apply_optional_hex_key(key, value, line_no, &mut update.cursor_color, report)
            }
            "cursor-text" => {
                apply_optional_hex_key(key, value, line_no, &mut update.cursor_text_color, report)
            }
            "cursor-opacity" => {
                if value.is_empty() {
                    update.cursor_opacity_percent = Some(DEFAULT_CURSOR_OPACITY_PERCENT);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(opacity) = parse_finite_f64(value)
                    && (0.0..=1.0).contains(&opacity)
                {
                    let pct = (opacity * 100.0).round() as u8;
                    update.cursor_opacity_percent = Some(clamp_cursor_opacity_percent(pct));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `cursor-opacity` `{value}` (expected 0.0..=1.0)"
                    ));
                }
            }
            "window-padding-x" => {
                if value.is_empty() {
                    update.padding_x_px = Some(DEFAULT_TERMINAL_PADDING_X_PX);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(px) = parse_ghostty_padding(value) {
                    update.padding_x_px = Some(clamp_terminal_padding_px(px));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `window-padding-x` `{value}` (expected non-negative integer)"
                    ));
                }
            }
            "window-padding-y" => {
                if value.is_empty() {
                    update.padding_y_px = Some(DEFAULT_TERMINAL_PADDING_Y_PX);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(px) = parse_ghostty_padding(value) {
                    update.padding_y_px = Some(clamp_terminal_padding_px(px));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `window-padding-y` `{value}` (expected non-negative integer)"
                    ));
                }
            }
            "scrollback-limit" => {
                if value.is_empty() {
                    update.scrollback_limit_bytes = Some(DEFAULT_SCROLLBACK_LIMIT_BYTES);
                    push_unique(&mut report.applied_keys, key);
                } else if let Ok(bytes) = value.parse::<usize>() {
                    update.scrollback_limit_bytes = Some(clamp_scrollback_limit_bytes(bytes));
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `scrollback-limit` `{value}` (expected unsigned byte count)"
                    ));
                }
            }
            "mouse-scroll-multiplier" => {
                if value.is_empty() {
                    update.mouse_scroll_multiplier = Some(DEFAULT_MOUSE_SCROLL_MULTIPLIER);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(mult) = parse_ghostty_mouse_scroll_multiplier(value) {
                    update.mouse_scroll_multiplier = Some(mult);
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `mouse-scroll-multiplier` `{value}` (expected positive number or precision:N,discrete:M)"
                    ));
                }
            }
            "copy-on-select" => {
                if value.is_empty() {
                    update.copy_on_select = Some(false);
                    push_unique(&mut report.applied_keys, key);
                } else if value.eq_ignore_ascii_case("clipboard") {
                    update.copy_on_select = Some(true);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(flag) = parse_ghostty_bool(value) {
                    // Ghostty `true` copies to its private selection pasteboard only; OwO Mux has none, so only `clipboard` maps on.
                    update.copy_on_select = Some(false);
                    push_unique(&mut report.applied_keys, key);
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
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(flag) = parse_ghostty_bool(value) {
                    update.clipboard_paste_protection = Some(flag);
                    push_unique(&mut report.applied_keys, key);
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
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(flag) = parse_ghostty_bool(value) {
                    update.macos_option_as_alt = Some(flag);
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `macos-option-as-alt` `{value}` (expected true, false, left, or right)"
                    ));
                }
            }
            "mouse-hide-while-typing" => {
                if value.is_empty() {
                    update.mouse_hide_while_typing = Some(false);
                    push_unique(&mut report.applied_keys, key);
                } else if let Some(flag) = parse_ghostty_bool(value) {
                    update.mouse_hide_while_typing = Some(flag);
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `mouse-hide-while-typing` `{value}` (expected true or false)"
                    ));
                }
            }
            "clipboard-write" => {
                if value.is_empty() {
                    update.clipboard_write_policy = Some(TerminalClipboardWritePolicy::Allow);
                    push_unique(&mut report.applied_keys, key);
                } else if value.eq_ignore_ascii_case("ask") {
                    update.clipboard_write_policy = Some(TerminalClipboardWritePolicy::Deny);
                    report.warnings.push(format!(
                        "line {line_no}: `clipboard-write = ask` is not interactive in OwO Mux; mapped to deny"
                    ));
                    push_unique(&mut report.applied_keys, key);
                } else if let Ok(policy) = TerminalClipboardWritePolicy::parse(value) {
                    update.clipboard_write_policy = Some(policy);
                    push_unique(&mut report.applied_keys, key);
                } else {
                    report.warnings.push(format!(
                        "line {line_no}: invalid `clipboard-write` `{value}` (expected allow, deny, or ask)"
                    ));
                }
            }
            _ => {
                push_unique(&mut report.ignored_keys, key);
            }
        }
    }

    fn finish(mut self) -> (TerminalSettingsUpdate, GhosttyImportReport) {
        let sanitized_features = if self.font_features_touched {
            let sanitized = sanitize_font_features(&self.accumulated_font_features);
            if self.accumulated_font_features.len() > MAX_TERMINAL_FONT_FEATURES
                && sanitized.len() == MAX_TERMINAL_FONT_FEATURES
            {
                self.report.warnings.push(format!(
                    "truncated `font-feature` list to maximum of {MAX_TERMINAL_FONT_FEATURES} entries"
                ));
            }
            self.update.font_features = Some(sanitized.clone());
            sanitized
        } else {
            Vec::new()
        };

        // Ghostty enables programming ligatures by default unless both `-calt` and `-liga` are disabled.
        let calt_disabled = sanitized_features
            .iter()
            .any(|(tag, val)| tag == "calt" && *val == 0);
        let liga_disabled = sanitized_features
            .iter()
            .any(|(tag, val)| tag == "liga" && *val == 0);
        self.update.font_ligatures = Some(!(calt_disabled && liga_disabled));

        (self.update, self.report)
    }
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

/// Parses a Ghostty `palette = N=#RRGGBB` or `N=RRGGBB` entry for indices `0..=255`.
fn parse_ghostty_palette_entry(value: &str) -> Option<(usize, u32)> {
    let (idx_raw, color_raw) = value.split_once('=')?;
    let idx = idx_raw.trim().parse::<usize>().ok()?;
    if idx >= FULL_PALETTE_LEN {
        return None;
    }
    let rgb = parse_hex_rgb_color(color_raw.trim())?;
    Some((idx, rgb))
}

/// Parses Ghostty `mouse-scroll-multiplier` accepting scalar `N` or `precision:N,discrete:M`.
fn parse_ghostty_mouse_scroll_multiplier(value: &str) -> Option<u8> {
    let trimmed = value.trim();
    if let Some(scalar) = parse_finite_f64(trimmed) {
        if scalar <= 0.0 {
            return None;
        }
        let clamped = scalar.round().clamp(
            f64::from(MIN_MOUSE_SCROLL_MULTIPLIER),
            f64::from(MAX_MOUSE_SCROLL_MULTIPLIER),
        ) as u8;
        return Some(clamp_mouse_scroll_multiplier(clamped));
    }

    let mut discrete: Option<f64> = None;
    let mut precision: Option<f64> = None;
    let mut saw_any = false;
    for part in trimmed.split(',') {
        let segment = part.trim();
        if segment.is_empty() {
            return None;
        }
        let (mode, num_raw) = segment.split_once(':')?;
        let num = parse_finite_f64(num_raw)?;
        if num <= 0.0 {
            return None;
        }
        match mode.trim().to_ascii_lowercase().as_str() {
            "discrete" => discrete = Some(num),
            "precision" => precision = Some(num),
            _ => return None,
        }
        saw_any = true;
    }
    if !saw_any {
        return None;
    }
    let chosen = discrete.or(precision)?;
    let clamped = chosen.round().clamp(
        f64::from(MIN_MOUSE_SCROLL_MULTIPLIER),
        f64::from(MAX_MOUSE_SCROLL_MULTIPLIER),
    ) as u8;
    Some(clamp_mouse_scroll_multiplier(clamped))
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
