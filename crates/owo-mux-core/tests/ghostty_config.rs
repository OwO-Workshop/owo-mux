use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    DEFAULT_CELL_HEIGHT_ADJUST_PX, DEFAULT_GHOSTTY_MACOS_RELATIVE_PATH,
    DEFAULT_GHOSTTY_XDG_RELATIVE_PATH, DEFAULT_MOUSE_SCROLL_MULTIPLIER,
    DEFAULT_TERMINAL_FONT_FAMILY, DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT, GhosttyConfigError,
    MAX_GHOSTTY_CONFIG_BYTES, MAX_INCLUDE_DEPTH, MAX_INCLUDED_FILES, TerminalClipboardWritePolicy,
    TerminalCursorStyle, TerminalPalettePreset, TerminalSettings, default_ghostty_config_paths,
    discover_default_ghostty_config_path, load_ghostty_config_file, load_ghostty_config_snapshot,
    parse_ghostty_config,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "owo-mux-ghostty-config-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn ghostty_config_parses_all_supported_keys_quotes_comments_and_palettes() {
    let raw = r##"
# Full-line Ghostty comment
   # Indented comment

font-family = "JetBrains Mono"
font-family = "Symbols Nerd Font"
font-size = 15.6
font-feature = +calt, -liga
font-feature = ss01=2
adjust-cell-height = 10%
theme = light:Solarized Light,dark:Tokyo Night
palette = 0=#15161e
palette = 15=c0caf5
background = #1a1b26
foreground = c0caf5
selection-background = #283457
selection-foreground = #ffffff
bold-is-bright = true
minimum-contrast = 3.5
cursor-style = bar
cursor-style-blink = true
cursor-color = #7aa2f7
cursor-text = #101010
cursor-opacity = 0.85
window-padding-x = 12,16
window-padding-y = 8
scrollback-limit = 20000000
copy-on-select = clipboard
macos-option-as-alt = left
mouse-hide-while-typing = true
clipboard-write = allow
window-decoration = false
window-decoration = true
macos-titlebar-style = hidden
"##;

    let (update, report) = parse_ghostty_config(raw);
    assert!(
        report.warnings.is_empty(),
        "unexpected warnings: {:?}",
        report.warnings
    );
    assert_eq!(
        report.ignored_keys,
        vec![
            "window-decoration".to_string(),
            "macos-titlebar-style".to_string()
        ]
    );
    assert!(report.applied_keys.contains(&"font-family".to_string()));
    assert!(report.applied_keys.contains(&"palette".to_string()));
    assert!(report.applied_keys.contains(&"theme".to_string()));

    let mut settings = TerminalSettings::default();
    settings.apply_update(&update);
    assert_eq!(settings.font_family, "JetBrains Mono");
    assert_eq!(settings.font_size_px, 16);
    assert_eq!(
        settings.font_features,
        vec![
            ("calt".to_string(), 1),
            ("liga".to_string(), 0),
            ("ss01".to_string(), 2)
        ]
    );
    assert_eq!(settings.line_height_percent, 156);
    assert_eq!(settings.cell_height_adjust_px, 0);
    assert!(settings.font_ligatures);
    assert_eq!(
        settings.ansi_palette_preset,
        TerminalPalettePreset::TokyoNight
    );
    assert_eq!(settings.ansi_palette_overrides[0], Some(0x15161E));
    assert_eq!(settings.ansi_palette_overrides[15], Some(0xC0CAF5));
    assert_eq!(settings.background_color, Some(0x1A1B26));
    assert_eq!(settings.foreground_color, Some(0xC0CAF5));
    assert_eq!(settings.selection_background, Some(0x283457));
    assert_eq!(settings.selection_foreground, Some(0xFFFFFF));
    assert!(settings.bold_is_bright);
    assert_eq!(settings.minimum_contrast_tenths, 35);
    assert_eq!(settings.cursor_style, TerminalCursorStyle::Bar);
    assert_eq!(settings.cursor_blink, Some(true));
    assert_eq!(settings.cursor_color, Some(0x7AA2F7));
    assert_eq!(settings.cursor_text_color, Some(0x101010));
    assert_eq!(settings.cursor_opacity_percent, 85);
    assert_eq!(settings.padding_x_px, 12);
    assert_eq!(settings.padding_y_px, 8);
    assert_eq!(settings.scrollback_limit_bytes, 20_000_000);
    assert!(settings.copy_on_select);
    assert!(settings.macos_option_as_alt);
    assert!(settings.mouse_hide_while_typing);
    assert_eq!(
        settings.clipboard_write_policy,
        TerminalClipboardWritePolicy::Allow
    );
}

#[test]
fn ghostty_config_handles_empty_resets_pixel_cell_height_and_warnings() {
    let raw = r##"
font-family = "First Font"
font-family =
font-family = "Second \"Quoted\" Font"
font-size = 16
adjust-cell-height = 2
font-feature = +liga
font-feature =
palette = 1=#ff0000
palette =
palette = 2=#00ff00
background = #111111
background =
cursor-style-blink = false
cursor-style-blink =
clipboard-write = ask
theme = Unknown Custom Theme
palette = 256=#ffffff
cursor-opacity = 1.5
not-a-valid-line
font-family = "unclosed
"##;

    let (update, report) = parse_ghostty_config(raw);
    assert_eq!(
        update.font_family.as_deref(),
        Some(r#"Second "Quoted" Font"#)
    );
    assert_eq!(
        update.line_height_percent,
        Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT)
    );
    assert_eq!(update.cell_height_adjust_px, Some(2));
    assert_eq!(update.font_features, Some(Vec::new()));
    assert!(update.clear_ansi_palette_overrides);
    assert_eq!(update.ansi_palette_overrides[1], None);
    assert_eq!(update.ansi_palette_overrides[2], Some(Some(0x00FF00)));
    assert_eq!(update.background_color, Some(None));
    assert_eq!(update.cursor_blink, Some(None));
    assert_eq!(
        update.clipboard_write_policy,
        Some(TerminalClipboardWritePolicy::Deny)
    );
    assert!(
        report.warnings.len() >= 6,
        "expected warnings for ask, unknown theme, bad palette, bad opacity, missing '=', unclosed quote; got {:?}",
        report.warnings
    );

    let (reset_update, reset_report) = parse_ghostty_config(
        "adjust-cell-height = 2\nfont-size = 16\nwindow-padding-x = 12,bad\nmacos-option-as-alt = false\n",
    );
    assert_eq!(
        reset_update.line_height_percent,
        Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT)
    );
    assert_eq!(reset_update.cell_height_adjust_px, Some(2));
    assert_eq!(reset_update.padding_x_px, None);
    assert_eq!(reset_report.warnings.len(), 1);
    assert_eq!(reset_update.macos_option_as_alt, Some(false));

    let (empty_reset, empty_report) = parse_ghostty_config("font-family =\nadjust-cell-height =\n");
    assert!(empty_report.warnings.is_empty());
    assert_eq!(
        empty_reset.font_family.as_deref(),
        Some(DEFAULT_TERMINAL_FONT_FAMILY)
    );
    assert_eq!(
        empty_reset.line_height_percent,
        Some(DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT)
    );
    assert_eq!(
        empty_reset.cell_height_adjust_px,
        Some(DEFAULT_CELL_HEIGHT_ADJUST_PX)
    );
}

#[test]
fn ghostty_config_loader_discovers_paths_and_enforces_safety_limits() -> TestResult {
    let dir = TempDir::new("loader")?;
    let paths = default_ghostty_config_paths(dir.path());
    assert_eq!(
        paths,
        vec![
            dir.path().join(DEFAULT_GHOSTTY_XDG_RELATIVE_PATH),
            dir.path().join(DEFAULT_GHOSTTY_MACOS_RELATIVE_PATH),
        ]
    );

    let valid_path = dir.path().join("config");
    fs::write(&valid_path, "theme = Nord\nfont-size = 14\n")?;
    let (update, report) = load_ghostty_config_file(&valid_path)?;
    assert_eq!(
        update.ansi_palette_preset,
        Some(TerminalPalettePreset::Nord)
    );
    assert_eq!(update.font_size_px, Some(14));
    assert!(report.warnings.is_empty());

    let too_large_path = dir.path().join("huge");
    fs::write(&too_large_path, vec![b'#'; MAX_GHOSTTY_CONFIG_BYTES + 1])?;
    assert!(matches!(
        load_ghostty_config_file(&too_large_path),
        Err(GhosttyConfigError::TooLarge { max_bytes, .. }) if max_bytes == MAX_GHOSTTY_CONFIG_BYTES
    ));

    assert!(matches!(
        load_ghostty_config_file(dir.path()),
        Err(GhosttyConfigError::NotRegularFile(_))
    ));

    let invalid_utf8_path = dir.path().join("bad-utf8");
    fs::write(&invalid_utf8_path, [0xFF, 0xFE, 0xFD])?;
    assert!(matches!(
        load_ghostty_config_file(&invalid_utf8_path),
        Err(GhosttyConfigError::InvalidUtf8(_))
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let symlink_path = dir.path().join("symlink-config");
        symlink(&valid_path, &symlink_path)?;
        let (sym_update, sym_report) = load_ghostty_config_file(&symlink_path)?;
        assert_eq!(
            sym_update.ansi_palette_preset,
            Some(TerminalPalettePreset::Nord)
        );
        assert_eq!(sym_update.font_size_px, Some(14));
        assert!(sym_report.warnings.is_empty());

        let dir_symlink = dir.path().join("symlink-dir");
        symlink(dir.path(), &dir_symlink)?;
        assert!(matches!(
            load_ghostty_config_file(&dir_symlink),
            Err(GhosttyConfigError::NotRegularFile(_))
        ));
    }

    Ok(())
}

#[test]
fn ghostty_config_resolves_includes_cycles_depth_count_and_inline_isolation() -> TestResult {
    let dir = TempDir::new("includes")?;
    let base_dir = dir.path().join("ghostty");
    fs::create_dir_all(&base_dir)?;

    let included = base_dir.join("colors.conf");
    fs::write(&included, "theme = Dracula\npalette = 232=#121314\n")?;
    let root = base_dir.join("config");
    fs::write(
        &root,
        "font-size = 15\nconfig-file = ?missing-optional.conf\nconfig-file = colors.conf\n",
    )?;

    let snap1 = load_ghostty_config_snapshot(&root)?;
    assert!(snap1.report.warnings.is_empty(), "{:?}", snap1.report.warnings);
    assert_eq!(snap1.update.font_size_px, Some(15));
    assert_eq!(
        snap1.update.ansi_palette_preset,
        Some(TerminalPalettePreset::Dracula)
    );
    assert_eq!(
        snap1.update.extended_palette_overrides.get(&232),
        Some(&Some(0x121314))
    );
    assert!(snap1.watch_paths.iter().any(|p| p.ends_with("missing-optional.conf")));

    // Editing an included file must change combined_blake3.
    fs::write(&included, "theme = Nord\npalette = 232=#abcdef\n")?;
    let snap2 = load_ghostty_config_snapshot(&root)?;
    assert_ne!(snap1.combined_blake3, snap2.combined_blake3);
    assert_eq!(
        snap2.update.ansi_palette_preset,
        Some(TerminalPalettePreset::Nord)
    );

    // Cycle detection via (dev, ino).
    let cyc_a = base_dir.join("cyc_a");
    let cyc_b = base_dir.join("cyc_b");
    fs::write(&cyc_a, "font-size = 13\nconfig-file = cyc_b\n")?;
    fs::write(&cyc_b, "config-file = cyc_a\n")?;
    let (_, cyc_report) = load_ghostty_config_file(&cyc_a)?;
    assert!(
        cyc_report
            .warnings
            .iter()
            .any(|w| w.contains("cyclic `config-file`")),
        "expected cycle warning, got {:?}",
        cyc_report.warnings
    );

    // Depth cap (MAX_INCLUDE_DEPTH = 8).
    for idx in 0..=(MAX_INCLUDE_DEPTH + 2) {
        let p = base_dir.join(format!("depth_{idx}"));
        let next = format!("config-file = depth_{}\n", idx + 1);
        fs::write(&p, next)?;
    }
    let (_, depth_report) = load_ghostty_config_file(&base_dir.join("depth_0"))?;
    assert!(
        depth_report
            .warnings
            .iter()
            .any(|w| w.contains("depth limit")),
        "expected depth limit warning, got {:?}",
        depth_report.warnings
    );

    // Included file count cap (MAX_INCLUDED_FILES = 16).
    let mut fanout = String::new();
    for idx in 0..=(MAX_INCLUDED_FILES + 2) {
        let name = format!("leaf_{idx}");
        fs::write(base_dir.join(&name), "font-size = 14\n")?;
        fanout.push_str(&format!("config-file = {name}\n"));
    }
    let fanout_root = base_dir.join("fanout_root");
    fs::write(&fanout_root, fanout)?;
    let (_, fanout_report) = load_ghostty_config_file(&fanout_root)?;
    assert!(
        fanout_report
            .warnings
            .iter()
            .any(|w| w.contains("count limit")),
        "expected count limit warning, got {:?}",
        fanout_report.warnings
    );

    // Inline parse_ghostty_config must NEVER resolve config-file from disk.
    let (inline_update, inline_report) =
        parse_ghostty_config(&format!("config-file = {}\n", included.display()));
    assert_eq!(inline_update.ansi_palette_preset, None);
    assert!(
        inline_report
            .warnings
            .iter()
            .any(|w| w.contains("inline config")),
        "expected inline config-file warning, got {:?}",
        inline_report.warnings
    );

    // Discovery finds ~/.config/ghostty/config first (including symlinks).
    let fake_home = TempDir::new("home")?;
    let xdg = fake_home.path().join(DEFAULT_GHOSTTY_XDG_RELATIVE_PATH);
    fs::create_dir_all(xdg.parent().ok_or("missing parent")?)?;
    fs::write(&xdg, "font-size = 16\n")?;
    assert_eq!(
        discover_default_ghostty_config_path(fake_home.path()),
        Some(xdg)
    );

    Ok(())
}

#[test]
fn ghostty_config_ligature_baseline_scroll_multiplier_cell_height_and_256_palette() {
    // Default Ghostty config enables ligatures unless both -calt and -liga are disabled.
    let (default_u, _) = parse_ghostty_config("font-size = 14\n");
    assert_eq!(default_u.font_ligatures, Some(true));

    let (only_calt_off, _) = parse_ghostty_config("font-feature = -calt\n");
    assert_eq!(only_calt_off.font_ligatures, Some(true));

    let (both_off, _) = parse_ghostty_config("font-feature = -calt, -liga\n");
    assert_eq!(both_off.font_ligatures, Some(false));

    // mouse-scroll-multiplier scalar, structured, reset, and invalid.
    let (scalar_u, scalar_r) = parse_ghostty_config("mouse-scroll-multiplier = 4.6\n");
    assert!(scalar_r.warnings.is_empty());
    assert_eq!(scalar_u.mouse_scroll_multiplier, Some(5));

    let (struct_u, struct_r) =
        parse_ghostty_config("mouse-scroll-multiplier = precision:0.5,discrete:6\n");
    assert!(struct_r.warnings.is_empty());
    assert_eq!(struct_u.mouse_scroll_multiplier, Some(6));

    let (prec_u, prec_r) = parse_ghostty_config("mouse-scroll-multiplier = precision:2\n");
    assert!(prec_r.warnings.is_empty());
    assert_eq!(prec_u.mouse_scroll_multiplier, Some(2));

    let (reset_u, reset_r) = parse_ghostty_config("mouse-scroll-multiplier =\n");
    assert!(reset_r.warnings.is_empty());
    assert_eq!(
        reset_u.mouse_scroll_multiplier,
        Some(DEFAULT_MOUSE_SCROLL_MULTIPLIER)
    );

    let (bad_u, bad_r) = parse_ghostty_config("mouse-scroll-multiplier = bogus:3\n");
    assert_eq!(bad_u.mouse_scroll_multiplier, None);
    assert_eq!(bad_r.warnings.len(), 1);

    // adjust-cell-height percent does not double-inflate 146%, and pixel delta preserves zoom precision.
    let (pct_u, _) = parse_ghostty_config("adjust-cell-height = 35%\n");
    assert_eq!(pct_u.line_height_percent, Some(181));
    assert_eq!(pct_u.cell_height_adjust_px, Some(0));

    let (px_u, _) = parse_ghostty_config("font-size = 13\nadjust-cell-height = 2\n");
    let mut settings = TerminalSettings::default();
    settings.apply_update(&px_u);
    assert_eq!(settings.effective_line_height_px(), 21.0);
    settings.font_size_px = 20;
    assert_eq!(settings.effective_line_height_px(), 31.0);

    // Full 0..=255 palette overrides.
    let (pal_u, pal_r) = parse_ghostty_config(
        "palette = 0=#010203\npalette = 16=#102030\npalette = 255=#fefdfc\npalette = 256=#ffffff\n",
    );
    assert_eq!(pal_r.warnings.len(), 1);
    assert_eq!(pal_u.ansi_palette_overrides[0], Some(Some(0x010203)));
    assert_eq!(
        pal_u.extended_palette_overrides.get(&16),
        Some(&Some(0x102030))
    );
    assert_eq!(
        pal_u.extended_palette_overrides.get(&255),
        Some(&Some(0xFEFDFC))
    );
}

#[test]
fn ghostty_config_maps_every_copy_on_select_value() {
    // Ghostty `true` copies to its private selection pasteboard only; OwO's setting writes the system clipboard.
    let cases = [
        ("copy-on-select = clipboard\n", true, false),
        ("copy-on-select = true\n", false, true),
        ("copy-on-select = false\n", false, false),
        ("copy-on-select =\n", false, false),
    ];
    for (raw, expected, warns) in cases {
        let (update, report) = parse_ghostty_config(raw);
        assert_eq!(update.copy_on_select, Some(expected), "{raw:?}");
        assert_eq!(
            report.applied_keys,
            vec!["copy-on-select".to_string()],
            "{raw:?}"
        );
        assert_eq!(
            !report.warnings.is_empty(),
            warns,
            "{raw:?}: {:?}",
            report.warnings
        );
    }
    let (update, report) = parse_ghostty_config("copy-on-select = maybe\n");
    assert_eq!(update.copy_on_select, None);
    assert_eq!(report.warnings.len(), 1);
}

#[test]
fn ghostty_config_maps_every_clipboard_paste_protection_value() {
    let cases = [
        ("clipboard-paste-protection = true\n", true),
        ("clipboard-paste-protection = false\n", false),
        ("clipboard-paste-protection =\n", true),
    ];
    for (raw, expected) in cases {
        let (update, report) = parse_ghostty_config(raw);
        assert_eq!(update.clipboard_paste_protection, Some(expected), "{raw:?}");
        assert_eq!(
            report.applied_keys,
            vec!["clipboard-paste-protection".to_string()],
            "{raw:?}"
        );
        assert!(report.warnings.is_empty(), "{raw:?}: {:?}", report.warnings);
        assert!(report.ignored_keys.is_empty(), "{raw:?}");
    }
    let (update, report) = parse_ghostty_config("clipboard-paste-protection = sometimes\n");
    assert_eq!(update.clipboard_paste_protection, None);
    assert_eq!(report.warnings.len(), 1);

    let mut settings = TerminalSettings::default();
    assert!(settings.clipboard_paste_protection);
    let (update, _) = parse_ghostty_config("clipboard-paste-protection = false\n");
    settings.apply_update(&update);
    assert!(!settings.clipboard_paste_protection);
}
