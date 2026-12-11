use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_WIDTH, ActiveAssetSelections, AmbientEventKind,
    AmbientGradientStop, AmbientLayerKind, AmbientLayerSpec, AmbientParticleGroupSpec,
    AmbientParticleMotion, AmbientPeriodicEventSpec, AmbientPreset, AmbientSliverState,
    AssetCategory, AssetError, AssetFileChange, AssetRegistry, BuddyPose, BuddyStateController,
    CockpitController, CustomAmbientSpec, CustomBuddyAsset, CustomBuddyFrameData,
    CustomBuddyFrameInput, CustomBuddyState, CustomPaletteAsset, Host, HostId, JsonValue,
    MAX_AMBIENT_JSON_BYTES, MAX_ASSET_ID_LEN, MAX_PALETTE_JSON_BYTES, SessionStatus, ThemeColors,
    ThemePreset, apply_chroma_key_rgba, default_assets_dir, local_pack_character_id,
    parse_ambient_state, parse_local_pack_character_id, render_custom_ambient_frame,
    render_custom_ambient_frame_bgra, render_custom_ambient_nv12_planes,
    render_custom_ambient_pixel, serialize_ambient_state, slice_strip_pose_frames,
    validate_asset_id, validate_buddy_selection_id, validate_custom_ambient_id,
    validate_custom_palette_id,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

static NEXT_TEST_DIR_ID: AtomicU64 = AtomicU64::new(1);

fn fresh_temp_assets_dir(prefix: &str) -> Result<PathBuf, std::io::Error> {
    let seq = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "owo-mux-assets-test-{prefix}-{}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&base)?;
    Ok(base)
}

fn sample_custom_ambient(id: &str) -> CustomAmbientSpec {
    CustomAmbientSpec {
        id: id.to_string(),
        label: "Sunset Tide".to_string(),
        speed: 1.0,
        gradient: vec![
            AmbientGradientStop {
                pos: 0.0,
                color: 0x1A0B2E,
            },
            AmbientGradientStop {
                pos: 0.55,
                color: 0x4A154B,
            },
            AmbientGradientStop {
                pos: 1.0,
                color: 0xFF6B6B,
            },
        ],
        layers: vec![
            AmbientLayerSpec {
                kind: AmbientLayerKind::Wave,
                color: 0x38BDF8,
                opacity: 0.45,
                frequency: 4.2,
                amplitude: 0.18,
                speed: 0.7,
                y_center: 0.55,
                sharpness: 24.0,
                phase: 0.0,
            },
            AmbientLayerSpec {
                kind: AmbientLayerKind::Nebula,
                color: 0xC084FC,
                opacity: 0.35,
                frequency: 1.8,
                amplitude: 0.45,
                speed: 0.4,
                y_center: 0.5,
                sharpness: 2.0,
                phase: 1.2,
            },
            AmbientLayerSpec {
                kind: AmbientLayerKind::Caustic,
                color: 0x22D3EE,
                opacity: 0.25,
                frequency: 3.0,
                amplitude: 0.5,
                speed: 0.9,
                y_center: 0.3,
                sharpness: 3.0,
                phase: 0.4,
            },
        ],
        particles: vec![
            AmbientParticleGroupSpec {
                motion: AmbientParticleMotion::Drift,
                color: 0xFDE68A,
                count: 10,
                size: 0.05,
                speed: 0.35,
                opacity: 0.85,
                direction: 1.0,
                seed: 7,
            },
            AmbientParticleGroupSpec {
                motion: AmbientParticleMotion::Swim,
                color: 0xF97316,
                count: 4,
                size: 0.09,
                speed: 0.45,
                opacity: 0.9,
                direction: -1.0,
                seed: 19,
            },
            AmbientParticleGroupSpec {
                motion: AmbientParticleMotion::Float,
                color: 0xBAE6FD,
                count: 6,
                size: 0.04,
                speed: 0.3,
                opacity: 0.7,
                direction: 1.0,
                seed: 31,
            },
        ],
        events: vec![
            AmbientPeriodicEventSpec {
                kind: AmbientEventKind::Streak,
                color: 0xFFFFFF,
                period_ms: 9_000,
                duration_ms: 2_000,
                offset_ms: 1_500,
                intensity: 0.9,
                size: 0.04,
            },
            AmbientPeriodicEventSpec {
                kind: AmbientEventKind::Burst,
                color: 0x7DD3FC,
                period_ms: 11_000,
                duration_ms: 3_500,
                offset_ms: 3_000,
                intensity: 0.8,
                size: 0.04,
            },
        ],
    }
}

fn minimal_valid_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.extend_from_slice(&[0, 0, 0, 0]);
    png
}

#[test]
fn slug_validation_accepts_boundaries_and_rejects_traversal_and_reserved_names() -> TestResult {
    assert_eq!(validate_asset_id("a")?, "a");
    assert_eq!(validate_asset_id("0")?, "0");
    assert_eq!(validate_asset_id("neon_sunset-2")?, "neon_sunset-2");

    let max_id = "a".repeat(MAX_ASSET_ID_LEN);
    assert_eq!(validate_asset_id(&max_id)?, max_id);

    let too_long = "a".repeat(MAX_ASSET_ID_LEN + 1);
    assert!(matches!(
        validate_asset_id(&too_long),
        Err(AssetError::InvalidId { .. })
    ));

    for invalid in [
        "",
        " ",
        "-leading-dash",
        "_leading_underscore",
        "UpperCase",
        "has space",
        "../escape",
        "..\\escape",
        "a/b",
        "a\\b",
        "foo.json",
        "..",
        ".",
        "null\0byte",
    ] {
        assert!(
            matches!(
                validate_asset_id(invalid),
                Err(AssetError::InvalidId { .. })
            ),
            "expected invalid slug rejection for {invalid:?}"
        );
    }

    for built_in_palette in [
        "owo-brass",
        "midnight",
        "nord",
        "gruvbox",
        "catppuccin",
        "tokyo_night",
        "monochrome_dark",
        "slate-light",
        "monochrome_light",
        "default",
        "light",
    ] {
        assert!(
            matches!(
                validate_custom_palette_id(built_in_palette),
                Err(AssetError::ReservedId {
                    category: AssetCategory::Palette,
                    ..
                })
            ),
            "expected reserved built-in palette rejection for {built_in_palette}"
        );
    }

    for built_in_ambient in [
        "aurora_drift",
        "liquid_plasma",
        "breathing_moire",
        "lava_flow",
        "aquarium",
        "space",
        "assembly_line",
    ] {
        assert!(
            matches!(
                validate_custom_ambient_id(built_in_ambient),
                Err(AssetError::ReservedId {
                    category: AssetCategory::Ambient,
                    ..
                })
            ),
            "expected reserved built-in ambient rejection for {built_in_ambient}"
        );
    }

    let expected = PathBuf::from("/workspace/home/Library/Application Support/owo/mux/assets");
    assert_eq!(
        default_assets_dir(&PathBuf::from("/workspace/home")),
        expected
    );

    let home = fresh_temp_assets_dir("migrate-home")?;
    let canonical_assets = default_assets_dir(&home);
    let legacy_assets = home.join(owo_mux_core::LEGACY_ASSETS_DIR_RELATIVE_PATH);
    let mut legacy_reg = AssetRegistry::load_from_dir(&legacy_assets)?;
    legacy_reg.save_palette(CustomPaletteAsset {
        id: "legacy_brass".into(),
        label: "Legacy Brass".into(),
        colors: ThemeColors::from_preset(ThemePreset::Nord),
    })?;
    legacy_reg.save_selections(&ActiveAssetSelections {
        palette_id: Some("legacy_brass".into()),
        workspace_buddy_id: None,
        workspace_pack_id: None,
    })?;

    let canonical_reg = AssetRegistry::load_from_dir(&canonical_assets)?;
    assert!(canonical_reg.palette("legacy_brass").is_some());
    assert_eq!(canonical_reg.root_dir(), Some(canonical_assets.as_path()));
    let selections = AssetRegistry::load_selections(&canonical_assets)?;
    assert_eq!(selections.palette_id.as_deref(), Some("legacy_brass"));

    canonical_reg.save_selections(&ActiveAssetSelections {
        palette_id: Some("legacy_brass".into()),
        workspace_buddy_id: None,
        workspace_pack_id: None,
    })?;
    let reloaded_after_selections = AssetRegistry::load_from_dir(&canonical_assets)?;
    assert!(reloaded_after_selections.palette("legacy_brass").is_some());
    let _ = fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn staged_asset_saves_update_memory_now_and_leave_disk_to_the_returned_change() -> TestResult {
    let dir = fresh_temp_assets_dir("staged")?;
    let mut registry = AssetRegistry::load_from_dir(&dir)?;
    let palette = CustomPaletteAsset {
        id: "cyber_dusk".into(),
        label: "Cyber Dusk".into(),
        colors: ThemeColors::from_preset(ThemePreset::Midnight),
    };
    let palette_path = dir.join("palettes").join("cyber_dusk.json");

    let (saved, change) = registry.stage_palette(palette.clone())?;
    assert_eq!(saved, palette);
    assert_eq!(registry.palette("cyber_dusk"), Some(&palette));
    assert!(!palette_path.exists(), "staging must not touch disk");
    let Some(AssetFileChange::Write { path, payload }) = change else {
        return Err("expected a palette write".into());
    };
    assert_eq!(path, palette_path);
    AssetFileChange::Write { path, payload }.apply()?;
    assert_eq!(
        AssetRegistry::load_from_dir(&dir)?.palette("cyber_dusk"),
        Some(&palette)
    );

    let (removed, change) = registry.stage_palette_removal("cyber_dusk")?;
    assert_eq!(removed, palette);
    assert!(registry.palette("cyber_dusk").is_none());
    assert!(
        palette_path.exists(),
        "staging a removal must not touch disk"
    );
    assert_eq!(
        change,
        Some(AssetFileChange::Remove {
            path: palette_path.clone()
        })
    );
    change.ok_or("expected a palette removal")?.apply()?;
    assert!(!palette_path.exists());

    let spec = sample_custom_ambient("sunset_tide");
    let ambient_path = dir.join("ambients").join("sunset_tide.json");
    let (_, change) = registry.stage_ambient(spec.clone())?;
    assert!(registry.ambient("sunset_tide").is_some());
    assert!(!ambient_path.exists());
    change.ok_or("expected an ambient write")?.apply()?;
    assert!(ambient_path.is_file());
    let (_, change) = registry.stage_ambient_removal("sunset_tide")?;
    assert!(registry.ambient("sunset_tide").is_none());
    change.ok_or("expected an ambient removal")?.apply()?;
    assert!(!ambient_path.exists());

    let selections = ActiveAssetSelections {
        palette_id: Some("cyber_dusk".into()),
        workspace_buddy_id: None,
        workspace_pack_id: None,
    };
    let change = registry.selections_change(&selections)?;
    assert!(!dir.join("selections.json").exists());
    change.ok_or("expected a selections write")?.apply()?;
    assert_eq!(AssetRegistry::load_selections(&dir)?, selections);

    assert_eq!(
        AssetRegistry::default().selections_change(&selections)?,
        None,
        "an in-memory registry has no file to change"
    );
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn staged_buddy_saves_and_removals_leave_disk_to_the_returned_change() -> TestResult {
    let dir = fresh_temp_assets_dir("staged-buddy")?;
    let mut registry = AssetRegistry::load_from_dir(&dir)?;
    let buddy_dir = dir.join("buddies").join("pixel_fox");
    fs::create_dir_all(&buddy_dir)?;
    fs::write(buddy_dir.join("error_0.png"), b"stale frame")?;
    let mut states = BTreeMap::new();
    states.insert(
        CustomBuddyState::Idle,
        vec![CustomBuddyFrameInput::Rgba {
            width: 1,
            height: 1,
            rgba: vec![10, 20, 30, 255],
        }],
    );

    let (saved, change) = registry.stage_buddy_sprite("pixel_fox", None, None, states)?;
    assert_eq!(registry.buddy("pixel_fox"), Some(&saved));
    assert!(
        !buddy_dir.join("manifest.json").exists(),
        "staging must not touch disk"
    );
    let change = change.ok_or("expected a buddy dir write")?;
    assert_eq!(change.path(), buddy_dir.as_path());
    change.apply()?;
    assert!(buddy_dir.join("manifest.json").is_file());
    assert!(buddy_dir.join("idle_0.rgba").is_file());
    assert!(
        !buddy_dir.join("error_0.png").exists(),
        "apply sweeps frames the new save no longer has"
    );
    assert_eq!(
        AssetRegistry::load_from_dir(&dir)?.buddy("pixel_fox"),
        Some(&saved)
    );

    let (removed, change) = registry.stage_buddy_sprite_removal("pixel_fox")?;
    assert_eq!(removed, saved);
    assert!(registry.buddy("pixel_fox").is_none());
    assert!(buddy_dir.exists(), "staging a removal must not touch disk");
    assert_eq!(
        change,
        Some(AssetFileChange::RemoveDir {
            dir: buddy_dir.clone()
        })
    );
    change.ok_or("expected a buddy dir removal")?.apply()?;
    assert!(!buddy_dir.exists());
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn scan_packs_reads_without_a_registry_and_replace_packs_swaps_them_in() -> TestResult {
    let dir = fresh_temp_assets_dir("scan-packs")?;
    let mut registry = AssetRegistry::load_from_dir(&dir)?;
    let pack_dir = dir.join("packs/demo-pack");
    fs::create_dir_all(&pack_dir)?;
    fs::write(pack_dir.join("bot.png"), minimal_png_header_bytes(2, 2))?;
    fs::write(
        pack_dir.join("pack.json"),
        r#"{"version": 1, "id": "demo-pack", "label": "Demo Pack", "hidden": false,
  "characters": [{"id": "bot", "strip_png": "bot.png", "frame_width": 2, "frame_height": 2, "frames_per_pose": 1}]}"#,
    )?;

    let scanned = AssetRegistry::scan_packs(&dir)?;
    assert!(
        registry.pack("demo-pack").is_none(),
        "scanning must not touch the registry"
    );
    registry.replace_packs(scanned);
    assert_eq!(
        registry.packs(),
        AssetRegistry::load_from_dir(&dir)?.packs()
    );
    assert!(registry.pack("demo-pack").is_some());
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn palette_crud_persists_atomically_and_reloads_cleanly() -> TestResult {
    let dir = fresh_temp_assets_dir("palette-crud")?;
    let mut registry = AssetRegistry::load_from_dir(&dir)?;
    assert!(registry.palettes().is_empty());

    let mut colors = ThemeColors::from_preset(ThemePreset::Midnight);
    colors.bg_window = 0x100820;
    colors.border_accent = 0xFF55AA;
    colors.terminal_bg = 0x0C0618;

    let palette = CustomPaletteAsset {
        id: "cyber_dusk".into(),
        label: "Cyber Dusk".into(),
        colors,
    };
    registry.save_palette(palette.clone())?;

    let saved_path = dir.join("palettes").join("cyber_dusk.json");
    assert!(saved_path.is_file());

    let reloaded = AssetRegistry::load_from_dir(&dir)?;
    assert_eq!(reloaded.palettes().len(), 1);
    assert_eq!(reloaded.palette("cyber_dusk"), Some(&palette));

    let mut selections = ActiveAssetSelections {
        palette_id: Some("cyber_dusk".into()),
        workspace_buddy_id: None,
        workspace_pack_id: None,
    };
    registry.save_selections(&selections)?;
    assert_eq!(AssetRegistry::load_selections(&dir)?, selections);

    let removed = registry.delete_palette("cyber_dusk")?;
    assert_eq!(removed, palette);
    assert!(!saved_path.exists());
    assert!(registry.palette("cyber_dusk").is_none());

    selections.palette_id = None;
    registry.save_selections(&selections)?;
    assert!(matches!(
        registry.delete_palette("cyber_dusk"),
        Err(AssetError::NotFound {
            category: AssetCategory::Palette,
            ..
        })
    ));

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn oversized_asset_files_are_rejected_with_typed_error() -> TestResult {
    let dir = fresh_temp_assets_dir("oversized")?;
    fs::create_dir_all(dir.join("palettes"))?;
    let big_palette = " ".repeat(MAX_PALETTE_JSON_BYTES + 64);
    fs::write(dir.join("palettes").join("too_big.json"), big_palette)?;
    assert!(matches!(
        CustomPaletteAsset::load_from_path(&dir.join("palettes").join("too_big.json")),
        Err(AssetError::PayloadTooLarge {
            category: AssetCategory::Palette,
            ..
        })
    ));

    fs::create_dir_all(dir.join("ambients"))?;
    let big_ambient = " ".repeat(MAX_AMBIENT_JSON_BYTES + 64);
    fs::write(dir.join("ambients").join("too_big.json"), big_ambient)?;
    assert!(matches!(
        CustomAmbientSpec::load_from_path(&dir.join("ambients").join("too_big.json")),
        Err(AssetError::PayloadTooLarge {
            category: AssetCategory::Ambient,
            ..
        })
    ));

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn ambient_crud_and_declarative_renderer_produce_consistent_rgba_bgra_and_nv12() -> TestResult {
    let dir = fresh_temp_assets_dir("ambient-crud")?;
    let mut registry = AssetRegistry::load_from_dir(&dir)?;

    let spec = sample_custom_ambient("sunset_tide");
    registry.save_ambient(spec.clone())?;
    let saved_path = dir.join("ambients").join("sunset_tide.json");
    assert!(saved_path.is_file());

    let reloaded = AssetRegistry::load_from_dir(&dir)?;
    let loaded_spec = reloaded
        .ambient("sunset_tide")
        .ok_or("expected reloaded custom ambient")?;
    assert_eq!(loaded_spec.id, "sunset_tide");
    assert_eq!(loaded_spec.label, "Sunset Tide");
    assert_eq!(loaded_spec.gradient.len(), 3);
    assert_eq!(loaded_spec.layers.len(), 3);
    assert_eq!(loaded_spec.particles.len(), 3);
    assert_eq!(loaded_spec.events.len(), 2);

    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let mut rgba_t0 = vec![0u8; width * height * 4];
    let mut rgba_t1 = vec![0u8; width * height * 4];
    let mut bgra_t0 = vec![0u8; width * height * 4];

    let written_rgba = render_custom_ambient_frame(loaded_spec, width, height, 2_000, &mut rgba_t0)
        .ok_or("expected RGBA custom ambient render")?;
    assert_eq!(written_rgba, rgba_t0.len());
    let written_bgra =
        render_custom_ambient_frame_bgra(loaded_spec, width, height, 2_000, &mut bgra_t0)
            .ok_or("expected BGRA custom ambient render")?;
    assert_eq!(written_bgra, bgra_t0.len());
    render_custom_ambient_frame(loaded_spec, width, height, 6_500, &mut rgba_t1)
        .ok_or("expected animated second custom ambient frame")?;
    assert_ne!(
        rgba_t0, rgba_t1,
        "custom ambient should animate across phase_ms"
    );

    for (x, y) in [(0, 0), (width / 2, height / 2), (width - 1, height - 1)] {
        let px_rgba = render_custom_ambient_pixel(loaded_spec, x, y, width, height, 2_000);
        let off = (y * width + x) * 4;
        assert_eq!(&rgba_t0[off..off + 4], &px_rgba);
        assert_eq!(bgra_t0[off], px_rgba[2]);
        assert_eq!(bgra_t0[off + 1], px_rgba[1]);
        assert_eq!(bgra_t0[off + 2], px_rgba[0]);
        assert_eq!(bgra_t0[off + 3], px_rgba[3]);
    }

    let y_stride = width + 16;
    let cbcr_stride = width + 16;
    let mut y_plane = vec![0u8; y_stride * height];
    let mut cbcr_plane = vec![0u8; cbcr_stride * (height / 2)];
    render_custom_ambient_nv12_planes(
        loaded_spec,
        width,
        height,
        2_000,
        &mut y_plane,
        y_stride,
        &mut cbcr_plane,
        cbcr_stride,
    )
    .ok_or("expected NV12 custom ambient render")?;
    assert!(y_plane.iter().any(|&v| v > 0));
    assert!(cbcr_plane.iter().any(|&v| v != 128));

    let state = AmbientSliverState::new(true, AmbientPreset::WatchmakerOrbitalArcs)
        .with_custom_ambient_id(Some("sunset_tide".into()));
    let encoded_state = serialize_ambient_state(&state);
    let parsed_state = parse_ambient_state(&encoded_state)?;
    assert_eq!(parsed_state, state);
    assert_eq!(parsed_state.custom_ambient_id(), Some("sunset_tide"));

    let deleted = registry.delete_ambient("sunset_tide")?;
    assert_eq!(deleted.id, "sunset_tide");
    assert!(!saved_path.exists());

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn buddy_sprite_crud_supports_pixel_grid_rgba_png_and_multi_state_animation() -> TestResult {
    let dir = fresh_temp_assets_dir("buddy-crud")?;
    let mut registry = AssetRegistry::load_from_dir(&dir)?;

    let mut palette_map = BTreeMap::new();
    palette_map.insert(".".to_string(), "#00000000".to_string());
    palette_map.insert("X".to_string(), "#38BDF8".to_string());
    palette_map.insert("O".to_string(), "#FDE047".to_string());

    let idle_frame = CustomBuddyFrameInput::PixelGrid {
        palette: palette_map.clone(),
        rows: vec!["..XX..".into(), ".XOOX.".into(), "..XX..".into()],
    };
    let working_frame_0 = CustomBuddyFrameInput::Rgba {
        width: 2,
        height: 2,
        rgba: vec![
            10, 200, 250, 255, 20, 210, 255, 255, 30, 190, 240, 255, 40, 180, 230, 255,
        ],
    };
    let working_frame_1 = CustomBuddyFrameInput::Rgba {
        width: 2,
        height: 2,
        rgba: vec![
            250, 200, 10, 255, 255, 210, 20, 255, 240, 190, 30, 255, 230, 180, 40, 255,
        ],
    };
    let png_frame = CustomBuddyFrameInput::Png {
        bytes: minimal_valid_png_bytes(4, 4),
    };

    let mut states = BTreeMap::new();
    states.insert(CustomBuddyState::Idle, vec![idle_frame]);
    states.insert(
        CustomBuddyState::Working,
        vec![working_frame_0, working_frame_1],
    );
    states.insert(CustomBuddyState::Attention, vec![png_frame]);

    let saved = registry.create_buddy_sprite(
        "pixel_fox",
        Some("Pixel Fox".into()),
        Some("Compact test companion".into()),
        states,
    )?;
    assert_eq!(saved.id, "pixel_fox");
    assert_eq!(saved.label, "Pixel Fox");
    assert!(dir.join("buddies/pixel_fox/manifest.json").is_file());
    assert!(dir.join("buddies/pixel_fox/idle_0.rgba").is_file());
    assert!(dir.join("buddies/pixel_fox/working_0.rgba").is_file());
    assert!(dir.join("buddies/pixel_fox/working_1.rgba").is_file());
    assert!(dir.join("buddies/pixel_fox/attention_0.png").is_file());

    let reloaded = AssetRegistry::load_from_dir(&dir)?;
    let loaded = reloaded
        .buddy("pixel_fox")
        .ok_or("expected reloaded custom buddy asset")?;
    assert_eq!(loaded.frames_for(CustomBuddyState::Idle).len(), 1);
    assert_eq!(loaded.frames_for(CustomBuddyState::Working).len(), 2);
    assert_eq!(loaded.frames_for(CustomBuddyState::Attention).len(), 1);
    assert!(matches!(
        loaded.frames_for(CustomBuddyState::Attention)[0],
        CustomBuddyFrameData::Png {
            width: 4,
            height: 4,
            ..
        }
    ));

    let character = loaded.to_character(|_png_bytes| Ok((4, 4, vec![255u8; 4 * 4 * 4])))?;
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let session_id = controller.create_session(&HostId::new("local"), "work".into(), None)?;
    controller.set_session_status(session_id, SessionStatus::Running)?;

    let mut buddies = BuddyStateController::new();
    buddies.set_custom_character_override(session_id, character.clone());

    let view_0 = buddies.project_buddies(&controller, 0);
    let view_1 = buddies.project_buddies(&controller, BuddyPose::Typing.frame_duration_ms());
    assert_eq!(view_0[0].custom_buddy_id.as_deref(), Some("pixel_fox"));
    assert_ne!(
        view_0[0]
            .custom_sprite
            .as_ref()
            .map(|grid| grid.content_hash()),
        view_1[0]
            .custom_sprite
            .as_ref()
            .map(|grid| grid.content_hash()),
        "multi-frame working state should advance across animation ticks"
    );
    assert!(
        buddies.next_frame_deadline_ms(&controller, 0).is_some(),
        "animated custom buddy should schedule next pose frame deadline"
    );

    buddies.clear_sprite_override(session_id);
    buddies.set_active_custom_buddy(Some(character));
    let view_all = buddies.project_buddies(&controller, 0);
    assert_eq!(view_all[0].custom_buddy_id.as_deref(), Some("pixel_fox"));
    assert!(view_all[0].custom_sprite.is_some());

    let removed = registry.delete_buddy_sprite("pixel_fox")?;
    assert_eq!(removed.id, "pixel_fox");
    assert!(!dir.join("buddies/pixel_fox").exists());

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn custom_buddy_rejects_invalid_png_and_ragged_pixel_grid() -> TestResult {
    let dir = fresh_temp_assets_dir("buddy-invalid")?;
    let mut registry = AssetRegistry::load_from_dir(&dir)?;

    let mut bad_png_states = BTreeMap::new();
    bad_png_states.insert(
        CustomBuddyState::Idle,
        vec![CustomBuddyFrameInput::Png {
            bytes: b"not-a-png".to_vec(),
        }],
    );
    assert!(matches!(
        registry.create_buddy_sprite("bad_png", None, None, bad_png_states),
        Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            ..
        })
    ));

    let mut palette = BTreeMap::new();
    palette.insert("X".to_string(), "#FFFFFF".to_string());
    let mut ragged_states = BTreeMap::new();
    ragged_states.insert(
        CustomBuddyState::Idle,
        vec![CustomBuddyFrameInput::PixelGrid {
            palette,
            rows: vec!["XX".into(), "XXX".into()],
        }],
    );
    assert!(matches!(
        registry.create_buddy_sprite("ragged", None, None, ragged_states),
        Err(AssetError::Validation {
            category: AssetCategory::Buddy,
            ..
        })
    ));

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn palette_and_ambient_json_roundtrip_helpers_validate_fields() -> TestResult {
    let mut colors_obj = BTreeMap::new();
    colors_obj.insert("bg_window".into(), JsonValue::String("#101020".into()));
    colors_obj.insert("border_accent".into(), JsonValue::String("#FF00AA".into()));
    let mut root = BTreeMap::new();
    root.insert("id".into(), JsonValue::String("synthwave".into()));
    root.insert("label".into(), JsonValue::String("Synthwave".into()));
    root.insert("base_preset".into(), JsonValue::String("midnight".into()));
    root.insert("colors".into(), JsonValue::Object(colors_obj));

    let parsed = CustomPaletteAsset::from_create_json(&JsonValue::Object(root))?;
    assert_eq!(parsed.id, "synthwave");
    assert_eq!(parsed.label, "Synthwave");
    assert_eq!(parsed.colors.bg_window, 0x101020);
    assert_eq!(parsed.colors.border_accent, 0xFF00AA);
    assert_eq!(
        parsed.colors.text_primary,
        ThemeColors::from_preset(ThemePreset::Midnight).text_primary
    );

    let serialized = parsed.to_json_string();
    let reparsed = CustomPaletteAsset::parse_json(&serialized)?;
    assert_eq!(reparsed, parsed);

    let ambient = sample_custom_ambient("ocean_glow");
    let ambient_json = ambient.to_json_string();
    let ambient_reparsed = CustomAmbientSpec::parse_json(&ambient_json)?;
    assert_eq!(ambient_reparsed.id, "ocean_glow");
    assert_eq!(ambient_reparsed.layers.len(), ambient.layers.len());
    assert_eq!(ambient_reparsed.particles.len(), ambient.particles.len());
    assert_eq!(ambient_reparsed.events.len(), ambient.events.len());
    let _ = CustomBuddyAsset::default_label_from_id("ocean_glow");
    Ok(())
}

fn minimal_png_header_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes
}

#[test]
fn local_buddy_pack_loads_validates_filters_hidden_and_slices_poses() -> TestResult {
    let dir = fresh_temp_assets_dir("local-packs")?;

    let hidden_dir = dir.join("packs/retro-pack");
    fs::create_dir_all(hidden_dir.join("strips"))?;
    fs::write(
        hidden_dir.join("strips/pixel-pal.png"),
        minimal_png_header_bytes(4, 8),
    )?;
    fs::write(
        hidden_dir.join("pack.json"),
        r#"{
  "version": 1,
  "id": "retro-pack",
  "label": "Retro Pack",
  "description": "Unlockable retro roster",
  "hidden": true,
  "chroma_key_rgb": [255, 0, 255],
  "characters": [
    {
      "id": "pixel-pal",
      "label": "Pixel Pal",
      "strip_png": "strips/pixel-pal.png",
      "frame_width": 2,
      "frame_height": 2,
      "frames_per_pose": 2
    }
  ]
}"#,
    )?;

    let public_dir = dir.join("packs/demo-pack");
    fs::create_dir_all(&public_dir)?;
    fs::write(public_dir.join("bot.png"), minimal_png_header_bytes(2, 2))?;
    fs::write(
        public_dir.join("pack.json"),
        r#"{
  "version": 1,
  "id": "demo-pack",
  "label": "Demo Pack",
  "hidden": false,
  "characters": [
    {
      "id": "bot",
      "strip_png": "bot.png",
      "frame_width": 2,
      "frame_height": 2,
      "frames_per_pose": 1
    }
  ]
}"#,
    )?;

    let registry = AssetRegistry::load_from_dir(&dir)?;
    assert_eq!(registry.packs().len(), 2);

    let locked_visible: Vec<&str> = registry
        .visible_packs(false)
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(locked_visible, vec!["demo-pack"]);

    let unlocked_visible: Vec<&str> = registry
        .visible_packs(true)
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(unlocked_visible, vec!["demo-pack", "retro-pack"]);

    let hidden_only: Vec<&str> = registry
        .hidden_packs()
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(hidden_only, vec!["retro-pack"]);

    let retro = registry
        .pack("retro-pack")
        .ok_or("retro-pack should load")?;
    let mut sheet_rgba = vec![0u8; 4 * 8 * 4];
    for row in 0..4usize {
        for frame in 0..2usize {
            let color = [
                ((row + 1) * 40) as u8,
                ((frame + 1) * 50) as u8,
                128u8,
                255u8,
            ];
            for py in 0..2usize {
                for px in 0..2usize {
                    let x = frame * 2 + px;
                    let y = row * 2 + py;
                    let idx = (y * 4 + x) * 4;
                    if px == 0 && py == 0 {
                        sheet_rgba[idx..idx + 4].copy_from_slice(&[255, 0, 255, 255]);
                    } else {
                        sheet_rgba[idx..idx + 4].copy_from_slice(&color);
                    }
                }
            }
        }
    }
    let decoded_pack = retro.to_pack(|_png| Ok((4, 8, sheet_rgba.clone())))?;
    assert_eq!(decoded_pack.id(), "retro-pack");
    assert_eq!(decoded_pack.label(), "Retro Pack");
    assert!(decoded_pack.hidden());
    assert_eq!(decoded_pack.characters().len(), 1);

    let pal = &decoded_pack.characters()[0];
    assert_eq!(pal.id(), "pack:retro-pack:pixel-pal");
    assert_eq!(pal.label(), "Pixel Pal");
    assert_eq!(pal.frames_for_pose(BuddyPose::Typing).len(), 2);
    assert_eq!(pal.frames_for_pose(BuddyPose::Waving).len(), 2);
    assert_eq!(pal.frames_for_pose(BuddyPose::Snoozing).len(), 2);
    assert_eq!(pal.frames_for_pose(BuddyPose::Alarmed).len(), 2);
    assert_eq!(
        &pal.frames_for_pose(BuddyPose::Typing)[0].rgba()[0..4],
        &[0, 0, 0, 0],
        "chroma-keyed magenta pixel must become fully transparent"
    );
    assert_eq!(
        &pal.frames_for_pose(BuddyPose::Typing)[0].rgba()[4..8],
        &[40, 50, 128, 255]
    );
    assert_eq!(
        &pal.frames_for_pose(BuddyPose::Alarmed)[1].rgba()[4..8],
        &[160, 100, 128, 255]
    );

    assert_eq!(
        local_pack_character_id("retro-pack", "pixel-pal"),
        "pack:retro-pack:pixel-pal"
    );
    assert_eq!(
        parse_local_pack_character_id("pack:retro-pack:pixel-pal"),
        Some(("retro-pack", "pixel-pal"))
    );
    assert_eq!(parse_local_pack_character_id("pack:../escape:hero"), None);
    assert!(validate_buddy_selection_id("pixel_fox").is_ok());
    assert!(validate_buddy_selection_id("pack:retro-pack:pixel-pal").is_ok());
    assert!(validate_buddy_selection_id("pack:../bad:hero").is_err());

    let selections = ActiveAssetSelections {
        palette_id: None,
        workspace_buddy_id: Some("pack:retro-pack:pixel-pal".into()),
        workspace_pack_id: Some("retro-pack".into()),
    };
    registry.save_selections(&selections)?;
    assert_eq!(AssetRegistry::load_selections(&dir)?, selections);

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn local_buddy_pack_rejects_path_traversal_symlinks_and_bad_slugs() -> TestResult {
    let dir = fresh_temp_assets_dir("local-packs-invalid")?;

    let traversal_dir = dir.join("packs/traversal-pack");
    fs::create_dir_all(&traversal_dir)?;
    fs::write(dir.join("outside.png"), minimal_png_header_bytes(2, 2))?;
    fs::write(
        traversal_dir.join("pack.json"),
        r#"{
  "version": 1,
  "id": "traversal-pack",
  "hidden": true,
  "characters": [
    {
      "id": "hero",
      "strip_png": "../outside.png",
      "frame_width": 2,
      "frame_height": 2,
      "frames_per_pose": 1
    }
  ]
}"#,
    )?;

    let bad_slug_dir = dir.join("packs/bad-char-pack");
    fs::create_dir_all(&bad_slug_dir)?;
    fs::write(
        bad_slug_dir.join("hero.png"),
        minimal_png_header_bytes(2, 2),
    )?;
    fs::write(
        bad_slug_dir.join("pack.json"),
        r#"{
  "version": 1,
  "id": "bad-char-pack",
  "hidden": false,
  "characters": [
    {
      "id": "../evil",
      "strip_png": "hero.png",
      "frame_width": 2,
      "frame_height": 2,
      "frames_per_pose": 1
    }
  ]
}"#,
    )?;

    #[cfg(unix)]
    {
        let symlink_pack_dir = dir.join("packs/symlink-pack");
        fs::create_dir_all(&symlink_pack_dir)?;
        std::os::unix::fs::symlink(dir.join("outside.png"), symlink_pack_dir.join("linked.png"))?;
        fs::write(
            symlink_pack_dir.join("pack.json"),
            r#"{
  "version": 1,
  "id": "symlink-pack",
  "hidden": true,
  "characters": [
    {
      "id": "hero",
      "strip_png": "linked.png",
      "frame_width": 2,
      "frame_height": 2,
      "frames_per_pose": 1
    }
  ]
}"#,
        )?;
    }

    let registry = AssetRegistry::load_from_dir(&dir)?;
    assert!(
        registry.packs().is_empty(),
        "traversal, bad slug, and symlinked strip PNG packs must all be rejected"
    );

    let mut rgba = vec![255, 0, 255, 255, 250, 2, 253, 255, 10, 20, 30, 255];
    apply_chroma_key_rgba(&mut rgba, [255, 0, 255], 5);
    assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
    assert_eq!(&rgba[4..8], &[0, 0, 0, 0]);
    assert_eq!(&rgba[8..12], &[10, 20, 30, 255]);

    let one_row_rgba = vec![99u8; 2 * 2 * 4];
    let (idle, working, attention, error) = slice_strip_pose_frames(&one_row_rgba, 2, 2, 2, 2, 1)?;
    assert_eq!(idle.len(), 1);
    assert_eq!(working.len(), 1);
    assert_eq!(attention.len(), 1);
    assert_eq!(error.len(), 1);
    assert_eq!(idle[0], working[0]);

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
