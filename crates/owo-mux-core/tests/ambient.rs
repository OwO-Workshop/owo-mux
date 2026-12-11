use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_INTERVAL_MS, AMBIENT_FRAME_WIDTH, AMBIENT_SCHEMA_VERSION,
    AMBIENT_TARGET_FPS, AmbientCategory, AmbientPersistenceError, AmbientPreset,
    AmbientSliverState, DEFAULT_AMBIENT_STATE_RELATIVE_PATH, MAX_AMBIENT_HEIGHT, MAX_AMBIENT_WIDTH,
    VectorAmbientPreset, default_ambient_state_path, fast_sin, load_ambient_state,
    parse_ambient_state, render_ambient_frame, render_ambient_frame_bgra,
    render_ambient_nv12_planes, render_ambient_pixel, save_ambient_state_atomic,
    serialize_ambient_state,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Monotonic counter keeping temporary test directories unique across parallel test threads.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// RAII temporary directory cleaned up automatically when the test finishes.
struct TempDir {
    /// Absolute path to the created temporary directory.
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique temporary directory under `std::env::temp_dir()` with the given `prefix`.
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "owo-mux-ambient-core-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// Returns the filesystem path of this temporary directory.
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
fn presets_expose_canonical_order_ids_slugs_labels_descriptions_and_wraparound_cycling() {
    assert_eq!(
        AmbientPreset::ALL,
        [
            AmbientPreset::HarmonicRibbons,
            AmbientPreset::TopographicIsolines,
            AmbientPreset::ConstellationTelemetry,
            AmbientPreset::PrecisionOscilloscope,
            AmbientPreset::ArchitecturalHorizon,
            AmbientPreset::WatchmakerOrbitalArcs,
        ]
    );
    assert_eq!(AmbientPreset::default(), AmbientPreset::HarmonicRibbons);

    let expected = [
        (
            AmbientPreset::HarmonicRibbons,
            0u32,
            "harmonic_ribbons",
            "Harmonic Ribbons",
        ),
        (
            AmbientPreset::TopographicIsolines,
            1u32,
            "topographic_isolines",
            "Topographic Isolines",
        ),
        (
            AmbientPreset::ConstellationTelemetry,
            2u32,
            "constellation_telemetry",
            "Constellation Telemetry",
        ),
        (
            AmbientPreset::PrecisionOscilloscope,
            3u32,
            "precision_oscilloscope",
            "Precision Oscilloscope",
        ),
        (
            AmbientPreset::ArchitecturalHorizon,
            4u32,
            "architectural_horizon",
            "Architectural Horizon",
        ),
        (
            AmbientPreset::WatchmakerOrbitalArcs,
            5u32,
            "watchmaker_orbital_arcs",
            "Watchmaker Orbital Arcs",
        ),
    ];

    for (index, &(preset, id, slug, label)) in expected.iter().enumerate() {
        assert_eq!(preset.id(), id);
        assert_eq!(AmbientPreset::from_id(id), Some(preset));
        assert_eq!(VectorAmbientPreset::from_index(id), preset);
        assert_eq!(preset.vector_preset(), preset);
        assert_eq!(preset.slug(), slug);
        assert_eq!(AmbientPreset::from_slug(slug), Some(preset));
        assert_eq!(slug.parse::<AmbientPreset>(), Ok(preset));
        assert_eq!(preset.label(), label);
        assert!(!preset.description().is_empty());

        let next_expected = expected[(index + 1) % expected.len()].0;
        let prev_expected = expected[(index + expected.len() - 1) % expected.len()].0;
        assert_eq!(preset.next(), next_expected);
        assert_eq!(preset.prev(), prev_expected);
    }

    assert_eq!(AmbientPreset::from_id(6), None);
    assert_eq!(AmbientPreset::from_id(21), None);
    assert_eq!(AmbientPreset::from_id(u32::MAX), None);
    assert_eq!(AmbientPreset::from_slug("unknown"), None);
    assert_eq!(AmbientPreset::from_slug(""), None);
    assert!("unknown".parse::<AmbientPreset>().is_err());
}

#[test]
fn all_21_legacy_slugs_deserialize_cleanly_to_canonical_vector_presets_and_reserialize_canonically()
-> TestResult {
    let legacy_mappings = [
        ("aurora_drift", AmbientPreset::HarmonicRibbons),
        ("liquid_plasma", AmbientPreset::TopographicIsolines),
        ("breathing_moire", AmbientPreset::ConstellationTelemetry),
        ("lava_flow", AmbientPreset::PrecisionOscilloscope),
        ("aquarium", AmbientPreset::ArchitecturalHorizon),
        ("space", AmbientPreset::WatchmakerOrbitalArcs),
        ("assembly_line", AmbientPreset::HarmonicRibbons),
        ("corridor_crawl", AmbientPreset::TopographicIsolines),
        ("torchlit_dungeon", AmbientPreset::ConstellationTelemetry),
        ("rain_on_glass", AmbientPreset::PrecisionOscilloscope),
        ("koi_pond", AmbientPreset::ArchitecturalHorizon),
        ("solar_eclipse", AmbientPreset::WatchmakerOrbitalArcs),
        ("neon_skyline", AmbientPreset::HarmonicRibbons),
        ("campfire_night", AmbientPreset::TopographicIsolines),
        ("game_of_life", AmbientPreset::ConstellationTelemetry),
        ("boids_flock", AmbientPreset::PrecisionOscilloscope),
        ("sandpile", AmbientPreset::ArchitecturalHorizon),
        ("wave_tank", AmbientPreset::WatchmakerOrbitalArcs),
        ("reaction_diffusion", AmbientPreset::HarmonicRibbons),
        ("ant_colony", AmbientPreset::TopographicIsolines),
        ("gravity_orbits", AmbientPreset::ConstellationTelemetry),
    ];
    assert_eq!(legacy_mappings.len(), 21);

    for (legacy_slug, expected) in legacy_mappings {
        assert_eq!(
            AmbientPreset::from_slug(legacy_slug),
            Some(expected),
            "legacy slug `{legacy_slug}` should map to {expected:?}"
        );
        assert_eq!(
            legacy_slug.parse::<AmbientPreset>(),
            Ok(expected),
            "FromStr should parse legacy slug `{legacy_slug}`"
        );

        let raw_json = format!(r#"{{"version":1,"visible":true,"preset":"{legacy_slug}"}}"#);
        let parsed = parse_ambient_state(&raw_json)?;
        assert_eq!(parsed.preset(), expected);
        let reserialized = serialize_ambient_state(&parsed);
        assert!(
            reserialized.contains(&format!(r#""preset":"{}""#, expected.slug())),
            "re-serialized config should emit canonical slug `{}` instead of `{legacy_slug}`",
            expected.slug()
        );
    }
    Ok(())
}

#[test]
fn ambient_state_defaults_visible_and_tracks_visibility_preset_and_animation_gating() {
    let mut state = AmbientSliverState::default();
    assert!(state.is_visible());
    assert_eq!(state.preset(), AmbientPreset::HarmonicRibbons);
    assert!(state.should_animate(true));
    assert!(!state.should_animate(false));

    assert!(!state.toggle_visible());
    assert!(!state.is_visible());
    assert!(!state.should_animate(true));
    assert!(!state.should_animate(false));

    assert!(state.toggle_visible());
    assert!(state.is_visible());
    assert!(state.should_animate(true));
    assert!(!state.should_animate(false));

    assert_eq!(state.next_preset(), AmbientPreset::TopographicIsolines);
    assert_eq!(state.next_preset(), AmbientPreset::ConstellationTelemetry);
    assert_eq!(state.next_preset(), AmbientPreset::PrecisionOscilloscope);
    assert_eq!(state.next_preset(), AmbientPreset::ArchitecturalHorizon);
    assert_eq!(state.next_preset(), AmbientPreset::WatchmakerOrbitalArcs);
    assert_eq!(state.next_preset(), AmbientPreset::HarmonicRibbons);

    assert_eq!(state.prev_preset(), AmbientPreset::WatchmakerOrbitalArcs);
    assert_eq!(state.prev_preset(), AmbientPreset::ArchitecturalHorizon);
    assert_eq!(state.prev_preset(), AmbientPreset::PrecisionOscilloscope);
    assert_eq!(state.prev_preset(), AmbientPreset::ConstellationTelemetry);
    assert_eq!(state.prev_preset(), AmbientPreset::TopographicIsolines);
    assert_eq!(state.prev_preset(), AmbientPreset::HarmonicRibbons);

    state.set_preset(AmbientPreset::ConstellationTelemetry);
    assert_eq!(state.preset(), AmbientPreset::ConstellationTelemetry);

    assert!(!state.toggle_visible());
    assert!(!state.is_visible());
    assert!(!state.should_animate(true));
    assert_eq!(state.preset(), AmbientPreset::ConstellationTelemetry);
}

#[test]
fn ambient_persistence_round_trips_and_handles_missing_and_corrupt_files() -> TestResult {
    let home = Path::new("/home/user");
    assert_eq!(
        default_ambient_state_path(home),
        home.join(DEFAULT_AMBIENT_STATE_RELATIVE_PATH)
    );
    assert_eq!(AMBIENT_SCHEMA_VERSION, 1);

    let dir = TempDir::new("persist")?;
    let path = dir.path().join("nested").join("ambient.json");

    assert_eq!(load_ambient_state(&path)?, None);

    for visible in [false, true] {
        for preset in AmbientPreset::ALL {
            let state = AmbientSliverState::new(visible, preset);
            save_ambient_state_atomic(&path, &state)?;
            let loaded = load_ambient_state(&path)?;
            assert_eq!(loaded, Some(state.clone()));

            let serialized = serialize_ambient_state(&state);
            assert_eq!(parse_ambient_state(&serialized)?, state);
        }
    }

    assert_eq!(
        parse_ambient_state(r#"{"version":99,"visible":true,"preset":"harmonic_ribbons"}"#),
        Err(AmbientPersistenceError::UnsupportedVersion(99))
    );
    assert!(matches!(
        parse_ambient_state(r#"{"version":1,"visible":"yes","preset":"harmonic_ribbons"}"#),
        Err(AmbientPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_ambient_state(r#"{"version":1,"visible":true,"preset":"nope"}"#),
        Err(AmbientPersistenceError::Parse(_))
    ));
    assert!(matches!(
        parse_ambient_state("not json"),
        Err(AmbientPersistenceError::Parse(_))
    ));

    Ok(())
}

#[test]
fn fast_sin_matches_std_sin_within_tolerance_across_wide_range() {
    for step in -2_000..=2_000 {
        let x = (step as f32) * 0.025;
        let approx = fast_sin(x);
        let exact = x.sin();
        let diff = (approx - exact).abs();
        assert!(
            diff < 0.002,
            "fast_sin({x})={approx} diverged from sin({x})={exact} by {diff}"
        );
    }
}

#[test]
fn ambient_shader_renders_distinct_smooth_calm_frames_for_all_six_presets() -> TestResult {
    assert!((20..=30).contains(&AMBIENT_TARGET_FPS));
    assert_eq!(AMBIENT_FRAME_INTERVAL_MS, 1_000 / AMBIENT_TARGET_FPS);

    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let expected_bytes = width * height * 4;
    let mut frames: Vec<Vec<u8>> = Vec::new();

    for preset in AmbientPreset::ALL {
        let mut buf = vec![0u8; expected_bytes];
        let written = render_ambient_frame(preset, width, height, 4_200, &mut buf);
        assert_eq!(written, Some(expected_bytes));

        for pixel in buf.as_chunks::<4>().0 {
            assert_eq!(pixel[3], 255);
        }

        let sample_px = render_ambient_pixel(preset, width / 2, height / 2, width, height, 4_200);
        let offset = ((height / 2) * width + (width / 2)) * 4;
        assert_eq!(&buf[offset..offset + 4], &sample_px);

        let mut next_step_buf = vec![0u8; expected_bytes];
        assert_eq!(
            render_ambient_frame(
                preset,
                width,
                height,
                4_200 + u64::from(AMBIENT_FRAME_INTERVAL_MS),
                &mut next_step_buf
            ),
            Some(expected_bytes)
        );
        let avg_step_delta: f64 = buf
            .iter()
            .zip(next_step_buf.iter())
            .map(|(&a, &b)| f64::from(a.abs_diff(b)))
            .sum::<f64>()
            / (expected_bytes as f64);
        assert!(
            avg_step_delta < 4.0,
            "preset {preset:?} changed too abruptly in one frame ({avg_step_delta:.2})"
        );

        let mut later_buf = vec![0u8; expected_bytes];
        assert_eq!(
            render_ambient_frame(preset, width, height, 12_200, &mut later_buf),
            Some(expected_bytes)
        );
        assert_ne!(
            buf, later_buf,
            "preset {preset:?} should evolve visually over 8 seconds"
        );

        frames.push(buf);
    }

    for i in 0..frames.len() {
        for j in (i + 1)..frames.len() {
            assert_ne!(
                frames[i], frames[j],
                "presets {} and {} produced identical frames",
                i, j
            );
        }
    }

    let mut small = vec![0u8; 3];
    assert_eq!(
        render_ambient_frame(AmbientPreset::HarmonicRibbons, 1, 1, 0, &mut small),
        None
    );
    let mut ok_buf = vec![0u8; 4];
    assert_eq!(
        render_ambient_frame(AmbientPreset::HarmonicRibbons, 0, 1, 0, &mut ok_buf),
        None
    );
    assert_eq!(
        render_ambient_frame(AmbientPreset::HarmonicRibbons, 1, 0, 0, &mut ok_buf),
        None
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::HarmonicRibbons,
            MAX_AMBIENT_WIDTH + 1,
            1,
            0,
            &mut vec![0u8; (MAX_AMBIENT_WIDTH + 1) * 4]
        ),
        None
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::HarmonicRibbons,
            1,
            MAX_AMBIENT_HEIGHT + 1,
            0,
            &mut vec![0u8; (MAX_AMBIENT_HEIGHT + 1) * 4]
        ),
        None
    );
    assert_eq!(
        render_ambient_pixel(AmbientPreset::PrecisionOscilloscope, 0, 0, 0, 0, 0)[3],
        255
    );

    Ok(())
}

#[test]
fn vectorized_rgba_and_bgra_frames_match_scalar_pixel_reference_byte_for_byte() -> TestResult {
    let test_dims = [
        (1, 1),
        (2, 2),
        (3, 3),
        (5, 4),
        (7, 5),
        (AMBIENT_FRAME_WIDTH, AMBIENT_FRAME_HEIGHT),
        (MAX_AMBIENT_WIDTH, 4),
    ];
    let test_phases = [0u64, 2_600, 4_200, 5_500, 3_599_999];

    for &(width, height) in &test_dims {
        let byte_count = width * height * 4;
        let mut rgba = vec![0u8; byte_count];
        let mut bgra = vec![0u8; byte_count];

        for preset in AmbientPreset::ALL {
            for &phase_ms in &test_phases {
                assert_eq!(
                    render_ambient_frame(preset, width, height, phase_ms, &mut rgba),
                    Some(byte_count)
                );
                assert_eq!(
                    render_ambient_frame_bgra(preset, width, height, phase_ms, &mut bgra),
                    Some(byte_count)
                );

                for y in 0..height {
                    for x in 0..width {
                        let expected = render_ambient_pixel(preset, x, y, width, height, phase_ms);
                        let off = (y * width + x) * 4;
                        assert_eq!(
                            &rgba[off..off + 4],
                            &expected,
                            "RGBA mismatch for {preset:?} ({width}x{height}) at ({x},{y}) phase={phase_ms}"
                        );
                        assert_eq!(
                            &bgra[off..off + 4],
                            &[expected[2], expected[1], expected[0], expected[3]],
                            "BGRA mismatch for {preset:?} ({width}x{height}) at ({x},{y}) phase={phase_ms}"
                        );
                    }
                }
            }
        }
    }

    let mut tiny = vec![0u8; 3];
    assert_eq!(
        render_ambient_frame_bgra(AmbientPreset::HarmonicRibbons, 1, 1, 0, &mut tiny),
        None
    );
    let mut ok = vec![0u8; 4];
    assert_eq!(
        render_ambient_frame_bgra(AmbientPreset::HarmonicRibbons, 0, 1, 0, &mut ok),
        None
    );
    assert_eq!(
        render_ambient_frame_bgra(AmbientPreset::HarmonicRibbons, 1, 0, 0, &mut ok),
        None
    );
    assert_eq!(
        render_ambient_frame_bgra(
            AmbientPreset::HarmonicRibbons,
            MAX_AMBIENT_WIDTH + 1,
            1,
            0,
            &mut vec![0u8; (MAX_AMBIENT_WIDTH + 1) * 4]
        ),
        None
    );
    assert_eq!(
        render_ambient_frame_bgra(
            AmbientPreset::HarmonicRibbons,
            1,
            MAX_AMBIENT_HEIGHT + 1,
            0,
            &mut vec![0u8; (MAX_AMBIENT_HEIGHT + 1) * 4]
        ),
        None
    );

    Ok(())
}

#[test]
fn nv12_planes_validate_geometry_preserve_padding_and_invert_gpui_shader_matrix() -> TestResult {
    let mut y_small = vec![0u8; 16];
    let mut c_small = vec![0u8; 8];
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::HarmonicRibbons,
            0,
            2,
            0,
            &mut y_small,
            2,
            &mut c_small,
            2
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::HarmonicRibbons,
            2,
            0,
            0,
            &mut y_small,
            2,
            &mut c_small,
            2
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::HarmonicRibbons,
            3,
            2,
            0,
            &mut y_small,
            4,
            &mut c_small,
            4
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::HarmonicRibbons,
            2,
            3,
            0,
            &mut y_small,
            2,
            &mut c_small,
            2
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::HarmonicRibbons,
            4,
            2,
            0,
            &mut y_small,
            2,
            &mut c_small,
            4
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::HarmonicRibbons,
            4,
            2,
            0,
            &mut y_small,
            4,
            &mut c_small,
            2
        ),
        None
    );

    let sentinel = 0xA5u8;
    for &(width, height) in &[
        (2, 2),
        (6, 4),
        (10, 6),
        (AMBIENT_FRAME_WIDTH, AMBIENT_FRAME_HEIGHT),
    ] {
        let y_stride = width + 16;
        let cbcr_stride = width + 24;
        let mut y_plane = vec![sentinel; y_stride * height];
        let mut cbcr_plane = vec![sentinel; cbcr_stride * (height / 2)];
        let mut rgba = vec![0u8; width * height * 4];

        for preset in AmbientPreset::ALL {
            y_plane.fill(sentinel);
            cbcr_plane.fill(sentinel);
            assert_eq!(
                render_ambient_nv12_planes(
                    preset,
                    width,
                    height,
                    4_200,
                    &mut y_plane,
                    y_stride,
                    &mut cbcr_plane,
                    cbcr_stride,
                ),
                Some(())
            );
            assert_eq!(
                render_ambient_frame(preset, width, height, 4_200, &mut rgba),
                Some(width * height * 4)
            );

            for row in 0..height {
                for pad in width..y_stride {
                    assert_eq!(
                        y_plane[row * y_stride + pad],
                        sentinel,
                        "Y stride padding corrupted at row={row}, pad={pad}"
                    );
                }
            }
            for crow in 0..(height / 2) {
                for pad in width..cbcr_stride {
                    assert_eq!(
                        cbcr_plane[crow * cbcr_stride + pad],
                        sentinel,
                        "CbCr stride padding corrupted at crow={crow}, pad={pad}"
                    );
                }
            }

            let mut total_abs_err = 0.0f64;
            let mut sample_count = 0usize;
            for cy in 0..(height / 2) {
                for cx in 0..(width / 2) {
                    let cb = f32::from(cbcr_plane[cy * cbcr_stride + cx * 2]) / 255.0;
                    let cr = f32::from(cbcr_plane[cy * cbcr_stride + cx * 2 + 1]) / 255.0;
                    let mut avg_y = 0.0f32;
                    let mut avg_r = 0.0f32;
                    let mut avg_g = 0.0f32;
                    let mut avg_b = 0.0f32;
                    for dy in 0..2 {
                        for dx in 0..2 {
                            let x = cx * 2 + dx;
                            let y = cy * 2 + dy;
                            avg_y += f32::from(y_plane[y * y_stride + x]) / 255.0;
                            let off = (y * width + x) * 4;
                            avg_r += f32::from(rgba[off]) / 255.0;
                            avg_g += f32::from(rgba[off + 1]) / 255.0;
                            avg_b += f32::from(rgba[off + 2]) / 255.0;
                        }
                    }
                    avg_y *= 0.25;
                    avg_r *= 0.25;
                    avg_g *= 0.25;
                    avg_b *= 0.25;

                    let decoded_r = (avg_y + 1.4020 * cr - 0.7010).clamp(0.0, 1.0);
                    let decoded_g = (avg_y - 0.3441 * cb - 0.7141 * cr + 0.5291).clamp(0.0, 1.0);
                    let decoded_b = (avg_y + 1.7720 * cb - 0.8860).clamp(0.0, 1.0);

                    let err_r = (decoded_r - avg_r).abs() * 255.0;
                    let err_g = (decoded_g - avg_g).abs() * 255.0;
                    let err_b = (decoded_b - avg_b).abs() * 255.0;
                    assert!(
                        err_r < 3.0 && err_g < 3.0 && err_b < 3.0,
                        "NV12 GPUI shader round-trip error too large for {preset:?} ({width}x{height}) block ({cx},{cy}): r={err_r:.2} g={err_g:.2} b={err_b:.2}"
                    );
                    total_abs_err += f64::from(err_r + err_g + err_b);
                    sample_count += 3;
                }
            }
            let mean_err = total_abs_err / (sample_count as f64);
            assert!(
                mean_err < 1.0,
                "NV12 mean RGB round-trip error exceeded 1.0/255 for {preset:?}: {mean_err:.3}"
            );
        }
    }

    Ok(())
}

#[test]
fn ambient_category_classifies_all_6_presets_and_round_trips_slugs() {
    assert_eq!(AmbientCategory::ALL, [AmbientCategory::Vector]);
    assert_eq!(AmbientCategory::Vector.slug(), "vector");
    assert_eq!(AmbientCategory::Vector.label(), "Vector");
    assert_eq!(
        AmbientCategory::from_slug("vector"),
        Some(AmbientCategory::Vector)
    );
    assert_eq!(AmbientCategory::from_slug("zen"), None);
    assert_eq!(AmbientCategory::from_slug("animation"), None);
    assert_eq!(AmbientCategory::from_slug("simulation"), None);
    assert_eq!(AmbientCategory::from_slug("unknown"), None);
    assert_eq!(AmbientCategory::from_slug(""), None);

    for preset in AmbientPreset::ALL {
        assert_eq!(preset.category(), AmbientCategory::Vector);
    }
}

#[test]
fn ambient_state_falls_back_to_legacy_owo_mux_and_migrates_with_0700_0600() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new("ambient-migrate")?;
    let canonical = default_ambient_state_path(home.path());
    let legacy = home
        .path()
        .join(owo_mux_core::LEGACY_AMBIENT_STATE_RELATIVE_PATH);

    let legacy_state = AmbientSliverState::new(true, AmbientPreset::PrecisionOscilloscope);
    save_ambient_state_atomic(&legacy, &legacy_state)?;

    assert_eq!(load_ambient_state(&canonical)?, Some(legacy_state));

    let migrated_state = AmbientSliverState::new(false, AmbientPreset::WatchmakerOrbitalArcs);
    save_ambient_state_atomic(&canonical, &migrated_state)?;

    let owo_dir = home.path().join("Library/Application Support/owo");
    let mux_dir = owo_dir.join("mux");
    assert_eq!(
        fs::symlink_metadata(&owo_dir)?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&mux_dir)?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&canonical)?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(load_ambient_state(&canonical)?, Some(migrated_state));
    Ok(())
}
