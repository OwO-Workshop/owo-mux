use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use code_buddy_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_INTERVAL_MS, AMBIENT_FRAME_WIDTH, AMBIENT_SCHEMA_VERSION,
    AMBIENT_TARGET_FPS, AmbientPersistenceError, AmbientPreset, AmbientSliverState,
    DEFAULT_AMBIENT_STATE_RELATIVE_PATH, MAX_AMBIENT_HEIGHT, MAX_AMBIENT_WIDTH,
    default_ambient_state_path, fast_sin, load_ambient_state, parse_ambient_state,
    render_ambient_frame, render_ambient_pixel, save_ambient_state_atomic, serialize_ambient_state,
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
            "code-buddy-ambient-core-test-{prefix}-{}-{id}",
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
fn presets_expose_canonical_order_ids_slugs_labels_and_wraparound_cycling() {
    assert_eq!(
        AmbientPreset::ALL,
        [
            AmbientPreset::AuroraDrift,
            AmbientPreset::LiquidPlasma,
            AmbientPreset::BreathingMoire,
            AmbientPreset::LavaFlow,
            AmbientPreset::Aquarium,
            AmbientPreset::Space,
        ]
    );

    let expected = [
        (
            AmbientPreset::AuroraDrift,
            0u32,
            "aurora_drift",
            "Aurora Drift",
        ),
        (
            AmbientPreset::LiquidPlasma,
            1u32,
            "liquid_plasma",
            "Liquid Plasma",
        ),
        (
            AmbientPreset::BreathingMoire,
            2u32,
            "breathing_moire",
            "Breathing Moiré",
        ),
        (AmbientPreset::LavaFlow, 3u32, "lava_flow", "Lava Flow"),
        (AmbientPreset::Aquarium, 4u32, "aquarium", "Aquarium"),
        (AmbientPreset::Space, 5u32, "space", "Space"),
    ];

    for (index, &(preset, id, slug, label)) in expected.iter().enumerate() {
        assert_eq!(preset.id(), id);
        assert_eq!(AmbientPreset::from_id(id), Some(preset));
        assert_eq!(preset.slug(), slug);
        assert_eq!(AmbientPreset::from_slug(slug), Some(preset));
        assert_eq!(preset.label(), label);

        let next_expected = expected[(index + 1) % expected.len()].0;
        let prev_expected = expected[(index + expected.len() - 1) % expected.len()].0;
        assert_eq!(preset.next(), next_expected);
        assert_eq!(preset.prev(), prev_expected);
    }

    assert_eq!(AmbientPreset::from_id(6), None);
    assert_eq!(AmbientPreset::from_id(u32::MAX), None);
    assert_eq!(AmbientPreset::from_slug("unknown"), None);
    assert_eq!(AmbientPreset::from_slug(""), None);
}

#[test]
fn ambient_state_defaults_hidden_and_tracks_visibility_preset_and_animation_gating() {
    let mut state = AmbientSliverState::default();
    assert!(!state.is_visible());
    assert_eq!(state.preset(), AmbientPreset::AuroraDrift);
    assert!(!state.should_animate(true));
    assert!(!state.should_animate(false));

    assert!(state.toggle_visible());
    assert!(state.is_visible());
    assert!(state.should_animate(true));
    assert!(!state.should_animate(false));

    assert_eq!(state.next_preset(), AmbientPreset::LiquidPlasma);
    assert_eq!(state.next_preset(), AmbientPreset::BreathingMoire);
    assert_eq!(state.next_preset(), AmbientPreset::LavaFlow);
    assert_eq!(state.next_preset(), AmbientPreset::Aquarium);
    assert_eq!(state.next_preset(), AmbientPreset::Space);
    assert_eq!(state.next_preset(), AmbientPreset::AuroraDrift);

    assert_eq!(state.prev_preset(), AmbientPreset::Space);
    assert_eq!(state.prev_preset(), AmbientPreset::Aquarium);
    state.set_preset(AmbientPreset::BreathingMoire);
    assert_eq!(state.preset(), AmbientPreset::BreathingMoire);

    assert!(!state.toggle_visible());
    assert!(!state.is_visible());
    assert!(!state.should_animate(true));
    assert_eq!(state.preset(), AmbientPreset::BreathingMoire);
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
            assert_eq!(loaded, Some(state));

            let serialized = serialize_ambient_state(&state);
            assert_eq!(parse_ambient_state(&serialized)?, state);
        }
    }

    assert_eq!(
        parse_ambient_state(r#"{"version":99,"visible":true,"preset":"aurora_drift"}"#),
        Err(AmbientPersistenceError::UnsupportedVersion(99))
    );
    assert!(matches!(
        parse_ambient_state(r#"{"version":1,"visible":"yes","preset":"aurora_drift"}"#),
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
    let mut step = -200;
    while step <= 200 {
        let angle = (step as f32) * 0.25;
        let approx = fast_sin(angle);
        let exact = angle.sin();
        let error = (approx - exact).abs();
        assert!(
            error < 0.0025,
            "fast_sin({angle})={approx} diverged from sin={exact} (err={error})"
        );
        step += 1;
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
        render_ambient_frame(AmbientPreset::AuroraDrift, 1, 1, 0, &mut small),
        None
    );
    let mut ok_buf = vec![0u8; 4];
    assert_eq!(
        render_ambient_frame(AmbientPreset::AuroraDrift, 0, 1, 0, &mut ok_buf),
        None
    );
    assert_eq!(
        render_ambient_frame(AmbientPreset::AuroraDrift, 1, 0, 0, &mut ok_buf),
        None
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::AuroraDrift,
            MAX_AMBIENT_WIDTH + 1,
            1,
            0,
            &mut vec![0u8; (MAX_AMBIENT_WIDTH + 1) * 4]
        ),
        None
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::AuroraDrift,
            1,
            MAX_AMBIENT_HEIGHT + 1,
            0,
            &mut vec![0u8; (MAX_AMBIENT_HEIGHT + 1) * 4]
        ),
        None
    );
    assert_eq!(
        render_ambient_pixel(AmbientPreset::LavaFlow, 0, 0, 0, 0, 0)[3],
        255
    );

    Ok(())
}

#[test]
fn aquarium_and_space_render_deterministic_non_blank_frames_across_event_phases() -> TestResult {
    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let expected_bytes = width * height * 4;

    for preset in [AmbientPreset::Aquarium, AmbientPreset::Space] {
        let mut frame_a = vec![0u8; expected_bytes];
        let mut frame_a_repeat = vec![0u8; expected_bytes];
        assert_eq!(
            render_ambient_frame(preset, width, height, 2_400, &mut frame_a),
            Some(expected_bytes)
        );
        assert_eq!(
            render_ambient_frame(preset, width, height, 2_400, &mut frame_a_repeat),
            Some(expected_bytes)
        );
        assert_eq!(
            frame_a, frame_a_repeat,
            "{preset:?} must render deterministically for identical phase_ms"
        );

        let mut unique_pixels = std::collections::HashSet::new();
        for pixel in frame_a.as_chunks::<4>().0 {
            assert_eq!(pixel[3], 255);
            unique_pixels.insert(*pixel);
        }
        assert!(
            unique_pixels.len() > 32,
            "{preset:?} should produce a rich multi-tone frame, got only {} unique colors",
            unique_pixels.len()
        );
    }

    let region_max_luma =
        |buf: &[u8], x_range: std::ops::Range<usize>, y_range: std::ops::Range<usize>| -> u16 {
            let mut best = 0u16;
            for y in y_range {
                for x in x_range.clone() {
                    let off = (y * width + x) * 4;
                    let luma =
                        u16::from(buf[off]) + u16::from(buf[off + 1]) + u16::from(buf[off + 2]);
                    best = best.max(luma);
                }
            }
            best
        };

    let mut aquarium_school = vec![0u8; expected_bytes];
    let mut aquarium_post_school = vec![0u8; expected_bytes];
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::Aquarium,
            width,
            height,
            2_600,
            &mut aquarium_school
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::Aquarium,
            width,
            height,
            5_400,
            &mut aquarium_post_school
        ),
        Some(expected_bytes)
    );
    assert_ne!(aquarium_school, aquarium_post_school);
    let school_corridor_active = region_max_luma(&aquarium_school, 64..92, 2..7);
    let school_corridor_after = region_max_luma(&aquarium_post_school, 64..92, 2..7);
    assert!(
        school_corridor_active > school_corridor_after.saturating_add(120),
        "Aquarium minnow school should brighten the center corridor during active crossing (active={school_corridor_active}, after={school_corridor_after})"
    );

    let mut aquarium_pre_burst = vec![0u8; expected_bytes];
    let mut aquarium_mid_burst = vec![0u8; expected_bytes];
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::Aquarium,
            width,
            height,
            3_400,
            &mut aquarium_pre_burst
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::Aquarium,
            width,
            height,
            5_500,
            &mut aquarium_mid_burst
        ),
        Some(expected_bytes)
    );
    let vent_col_before = region_max_luma(&aquarium_pre_burst, 30..44, 5..14);
    let vent_col_during = region_max_luma(&aquarium_mid_burst, 30..44, 5..14);
    assert!(
        vent_col_during > vent_col_before.saturating_add(140),
        "Aquarium seabed bubble burst should brighten the vent column during burst window (before={vent_col_before}, during={vent_col_during})"
    );

    let mut space_pre_comet = vec![0u8; expected_bytes];
    let mut space_mid_comet = vec![0u8; expected_bytes];
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::Space,
            width,
            height,
            1_750,
            &mut space_pre_comet
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::Space,
            width,
            height,
            2_700,
            &mut space_mid_comet
        ),
        Some(expected_bytes)
    );
    assert_ne!(space_pre_comet, space_mid_comet);
    let comet_region_before = region_max_luma(&space_pre_comet, 48..66, 5..10);
    let comet_region_during = region_max_luma(&space_mid_comet, 48..66, 5..10);
    assert!(
        comet_region_during > comet_region_before.saturating_add(180),
        "Space shooting-star streak should sharply brighten its trajectory window (before={comet_region_before}, during={comet_region_during})"
    );

    Ok(())
}
