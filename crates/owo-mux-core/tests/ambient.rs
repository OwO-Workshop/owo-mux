use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_INTERVAL_MS, AMBIENT_FRAME_WIDTH, AMBIENT_SCHEMA_VERSION,
    AMBIENT_TARGET_FPS, AmbientCategory, AmbientPersistenceError, AmbientPreset,
    AmbientSliverState, DEFAULT_AMBIENT_STATE_RELATIVE_PATH, MAX_AMBIENT_HEIGHT, MAX_AMBIENT_WIDTH,
    default_ambient_state_path, fast_sin, load_ambient_state, parse_ambient_state,
    render_ambient_frame, render_ambient_frame_bgra, render_ambient_nv12_planes,
    render_ambient_pixel, save_ambient_state_atomic, serialize_ambient_state,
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
            AmbientPreset::AssemblyLine,
            AmbientPreset::CorridorCrawl,
            AmbientPreset::TorchlitDungeon,
            AmbientPreset::RainOnGlass,
            AmbientPreset::KoiPond,
            AmbientPreset::SolarEclipse,
            AmbientPreset::NeonSkyline,
            AmbientPreset::CampfireNight,
            AmbientPreset::GameOfLife,
            AmbientPreset::BoidsFlock,
            AmbientPreset::Sandpile,
            AmbientPreset::WaveTank,
            AmbientPreset::ReactionDiffusion,
            AmbientPreset::AntColony,
            AmbientPreset::GravityOrbits,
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
        (
            AmbientPreset::AssemblyLine,
            6u32,
            "assembly_line",
            "Assembly Line",
        ),
        (
            AmbientPreset::CorridorCrawl,
            7u32,
            "corridor_crawl",
            "Corridor Crawl",
        ),
        (
            AmbientPreset::TorchlitDungeon,
            8u32,
            "torchlit_dungeon",
            "Torchlit Dungeon",
        ),
        (
            AmbientPreset::RainOnGlass,
            9u32,
            "rain_on_glass",
            "Rain on Glass",
        ),
        (AmbientPreset::KoiPond, 10u32, "koi_pond", "Koi Pond"),
        (
            AmbientPreset::SolarEclipse,
            11u32,
            "solar_eclipse",
            "Solar Eclipse",
        ),
        (
            AmbientPreset::NeonSkyline,
            12u32,
            "neon_skyline",
            "Neon Skyline",
        ),
        (
            AmbientPreset::CampfireNight,
            13u32,
            "campfire_night",
            "Campfire Night",
        ),
        (
            AmbientPreset::GameOfLife,
            14u32,
            "game_of_life",
            "Game of Life",
        ),
        (
            AmbientPreset::BoidsFlock,
            15u32,
            "boids_flock",
            "Boids Flock",
        ),
        (AmbientPreset::Sandpile, 16u32, "sandpile", "Falling Sand"),
        (AmbientPreset::WaveTank, 17u32, "wave_tank", "Wave Tank"),
        (
            AmbientPreset::ReactionDiffusion,
            18u32,
            "reaction_diffusion",
            "Reaction-Diffusion",
        ),
        (
            AmbientPreset::AntColony,
            19u32,
            "ant_colony",
            "Ant Colony",
        ),
        (
            AmbientPreset::GravityOrbits,
            20u32,
            "gravity_orbits",
            "Gravity Orbits",
        ),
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

    assert_eq!(AmbientPreset::from_id(21), None);
    assert_eq!(AmbientPreset::from_id(u32::MAX), None);
    assert_eq!(AmbientPreset::from_slug("unknown"), None);
    assert_eq!(AmbientPreset::from_slug(""), None);
}

#[test]
fn ambient_state_defaults_visible_and_tracks_visibility_preset_and_animation_gating() {
    let mut state = AmbientSliverState::default();
    assert!(state.is_visible());
    assert_eq!(state.preset(), AmbientPreset::AuroraDrift);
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

    assert_eq!(state.next_preset(), AmbientPreset::LiquidPlasma);
    assert_eq!(state.next_preset(), AmbientPreset::BreathingMoire);
    assert_eq!(state.next_preset(), AmbientPreset::LavaFlow);
    assert_eq!(state.next_preset(), AmbientPreset::Aquarium);
    assert_eq!(state.next_preset(), AmbientPreset::Space);
    assert_eq!(state.next_preset(), AmbientPreset::AssemblyLine);
    assert_eq!(state.next_preset(), AmbientPreset::CorridorCrawl);
    assert_eq!(state.next_preset(), AmbientPreset::TorchlitDungeon);
    assert_eq!(state.next_preset(), AmbientPreset::RainOnGlass);
    assert_eq!(state.next_preset(), AmbientPreset::KoiPond);
    assert_eq!(state.next_preset(), AmbientPreset::SolarEclipse);
    assert_eq!(state.next_preset(), AmbientPreset::NeonSkyline);
    assert_eq!(state.next_preset(), AmbientPreset::CampfireNight);
    assert_eq!(state.next_preset(), AmbientPreset::GameOfLife);
    assert_eq!(state.next_preset(), AmbientPreset::BoidsFlock);
    assert_eq!(state.next_preset(), AmbientPreset::Sandpile);
    assert_eq!(state.next_preset(), AmbientPreset::WaveTank);
    assert_eq!(state.next_preset(), AmbientPreset::ReactionDiffusion);
    assert_eq!(state.next_preset(), AmbientPreset::AntColony);
    assert_eq!(state.next_preset(), AmbientPreset::GravityOrbits);
    assert_eq!(state.next_preset(), AmbientPreset::AuroraDrift);

    assert_eq!(state.prev_preset(), AmbientPreset::GravityOrbits);
    assert_eq!(state.prev_preset(), AmbientPreset::AntColony);
    assert_eq!(state.prev_preset(), AmbientPreset::ReactionDiffusion);
    assert_eq!(state.prev_preset(), AmbientPreset::WaveTank);
    assert_eq!(state.prev_preset(), AmbientPreset::Sandpile);
    assert_eq!(state.prev_preset(), AmbientPreset::BoidsFlock);
    assert_eq!(state.prev_preset(), AmbientPreset::GameOfLife);
    assert_eq!(state.prev_preset(), AmbientPreset::CampfireNight);
    assert_eq!(state.prev_preset(), AmbientPreset::NeonSkyline);
    assert_eq!(state.prev_preset(), AmbientPreset::SolarEclipse);
    assert_eq!(state.prev_preset(), AmbientPreset::KoiPond);
    assert_eq!(state.prev_preset(), AmbientPreset::RainOnGlass);
    assert_eq!(state.prev_preset(), AmbientPreset::TorchlitDungeon);
    assert_eq!(state.prev_preset(), AmbientPreset::CorridorCrawl);
    assert_eq!(state.prev_preset(), AmbientPreset::AssemblyLine);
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
            assert_eq!(loaded, Some(state.clone()));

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
fn ambient_shader_renders_distinct_smooth_calm_frames_for_all_nine_presets() -> TestResult {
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
fn aquarium_space_and_assembly_line_render_deterministic_non_blank_frames_across_event_phases()
-> TestResult {
    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let expected_bytes = width * height * 4;

    for preset in [
        AmbientPreset::Aquarium,
        AmbientPreset::Space,
        AmbientPreset::AssemblyLine,
    ] {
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

    let mut factory_weld_idle = vec![0u8; expected_bytes];
    let mut factory_weld_sparks = vec![0u8; expected_bytes];
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::AssemblyLine,
            width,
            height,
            2_200,
            &mut factory_weld_idle
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::AssemblyLine,
            width,
            height,
            4_200,
            &mut factory_weld_sparks
        ),
        Some(expected_bytes)
    );
    assert_ne!(factory_weld_idle, factory_weld_sparks);
    let weld_zone_idle = region_max_luma(&factory_weld_idle, 74..92, 5..12);
    let weld_zone_sparks = region_max_luma(&factory_weld_sparks, 74..92, 5..12);
    assert!(
        weld_zone_sparks > weld_zone_idle.saturating_add(160),
        "Assembly Line robotic arc welder should sharply brighten the welding zone during spark bursts (idle={weld_zone_idle}, sparks={weld_zone_sparks})"
    );

    Ok(())
}

#[test]
fn corridor_crawl_renders_deterministic_varied_raycast_frames_without_panics_across_aspects_and_wraparound()
-> TestResult {
    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let expected_bytes = width * height * 4;

    let mut phase_zero = vec![0u8; expected_bytes];
    let mut phase_zero_repeat = vec![0u8; expected_bytes];
    let mut phase_loop_wrap = vec![0u8; expected_bytes];
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::CorridorCrawl,
            width,
            height,
            0,
            &mut phase_zero
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::CorridorCrawl,
            width,
            height,
            0,
            &mut phase_zero_repeat
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        phase_zero, phase_zero_repeat,
        "CorridorCrawl must render deterministically for identical phase_ms"
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::CorridorCrawl,
            width,
            height,
            24_000,
            &mut phase_loop_wrap
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        phase_zero, phase_loop_wrap,
        "CorridorCrawl must wrap seamlessly at its 24_000 ms patrol period"
    );

    let patrol_phases = [0u64, 4_200, 9_600, 16_800];
    let mut patrol_frames: Vec<Vec<u8>> = Vec::new();
    for &phase_ms in &patrol_phases {
        let mut buf = vec![0u8; expected_bytes];
        assert_eq!(
            render_ambient_frame(
                AmbientPreset::CorridorCrawl,
                width,
                height,
                phase_ms,
                &mut buf
            ),
            Some(expected_bytes)
        );
        let mut unique_pixels = std::collections::HashSet::new();
        let mut min_luma = u16::MAX;
        let mut max_luma = 0u16;
        for pixel in buf.as_chunks::<4>().0 {
            assert_eq!(pixel[3], 255);
            unique_pixels.insert(*pixel);
            let luma = u16::from(pixel[0]) + u16::from(pixel[1]) + u16::from(pixel[2]);
            min_luma = min_luma.min(luma);
            max_luma = max_luma.max(luma);
        }
        assert!(
            unique_pixels.len() > 48,
            "CorridorCrawl phase {phase_ms} should have rich pixel variance, got only {} unique colors",
            unique_pixels.len()
        );
        assert!(
            max_luma.saturating_sub(min_luma) > 120,
            "CorridorCrawl phase {phase_ms} should span dark corridor fog and lit panels (min={min_luma}, max={max_luma})"
        );
        patrol_frames.push(buf);
    }

    for i in 0..patrol_frames.len() {
        for j in (i + 1)..patrol_frames.len() {
            assert_ne!(
                patrol_frames[i], patrol_frames[j],
                "CorridorCrawl patrol phases {} and {} should render distinct corridor viewpoints",
                patrol_phases[i], patrol_phases[j]
            );
        }
    }

    let edge_dims = [
        (1, 1),
        (2, 2),
        (4, 32),
        (32, 32),
        (160, 18),
        (MAX_AMBIENT_WIDTH, 1),
        (MAX_AMBIENT_WIDTH, MAX_AMBIENT_HEIGHT),
    ];
    let wrap_phases = [0u64, 3_599_999, 3_600_000, u64::MAX - 17, u64::MAX];
    for &(w, h) in &edge_dims {
        let bytes = w * h * 4;
        let mut buf = vec![0u8; bytes];
        for &phase_ms in &wrap_phases {
            assert_eq!(
                render_ambient_frame(AmbientPreset::CorridorCrawl, w, h, phase_ms, &mut buf),
                Some(bytes)
            );
            let center_px =
                render_ambient_pixel(AmbientPreset::CorridorCrawl, w / 2, h / 2, w, h, phase_ms);
            let off = ((h / 2) * w + (w / 2)) * 4;
            assert_eq!(&buf[off..off + 4], &center_px);
            assert_eq!(center_px[3], 255);
        }
    }

    Ok(())
}

#[test]
fn torchlit_dungeon_renders_deterministic_firelight_archway_and_flickering_torches() -> TestResult {
    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let expected_bytes = width * height * 4;

    let mut frame_zero = vec![0u8; expected_bytes];
    let mut frame_zero_repeat = vec![0u8; expected_bytes];
    let mut frame_wrap = vec![0u8; expected_bytes];
    let mut frame_350 = vec![0u8; expected_bytes];

    assert_eq!(
        render_ambient_frame(
            AmbientPreset::TorchlitDungeon,
            width,
            height,
            0,
            &mut frame_zero
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        render_ambient_frame(
            AmbientPreset::TorchlitDungeon,
            width,
            height,
            0,
            &mut frame_zero_repeat
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        frame_zero, frame_zero_repeat,
        "TorchlitDungeon must render deterministically for identical phase_ms"
    );

    assert_eq!(
        render_ambient_frame(
            AmbientPreset::TorchlitDungeon,
            width,
            height,
            24_000,
            &mut frame_wrap
        ),
        Some(expected_bytes)
    );
    assert_eq!(
        frame_zero, frame_wrap,
        "TorchlitDungeon must wrap seamlessly at its 24_000 ms flicker period"
    );

    assert_eq!(
        render_ambient_frame(
            AmbientPreset::TorchlitDungeon,
            width,
            height,
            350,
            &mut frame_350
        ),
        Some(expected_bytes)
    );
    assert_ne!(
        frame_zero, frame_350,
        "TorchlitDungeon flickering flames and embers must animate between t=0 and t=350ms"
    );

    let zone_stats = |buf: &[u8], x0: usize, x1: usize, y0: usize, y1: usize| -> (f64, f64, f64) {
        let mut r_sum = 0.0;
        let mut g_sum = 0.0;
        let mut b_sum = 0.0;
        let mut count = 0.0;
        for y in y0..y1 {
            for x in x0..x1 {
                let off = (y * width + x) * 4;
                r_sum += f64::from(buf[off]);
                g_sum += f64::from(buf[off + 1]);
                b_sum += f64::from(buf[off + 2]);
                count += 1.0;
            }
        }
        (r_sum / count, g_sum / count, b_sum / count)
    };

    let (lt_r, lt_g, lt_b) = zone_stats(&frame_zero, 41, 49, 4, 11);
    let (rt_r, rt_g, rt_b) = zone_stats(&frame_zero, 111, 119, 4, 11);
    let (edge_r, edge_g, edge_b) = zone_stats(&frame_zero, 0, 8, 2, 14);
    let (arch_r, arch_g, arch_b) = zone_stats(&frame_zero, 76, 84, 6, 13);

    assert!(
        lt_r > 130.0 && lt_r > lt_g && lt_g > lt_b,
        "left torch zone should glow with warm amber firelight (rgb=({lt_r:.1},{lt_g:.1},{lt_b:.1}))"
    );
    assert!(
        rt_r > 130.0 && rt_r > rt_g && rt_g > rt_b,
        "right torch zone should glow with warm amber firelight (rgb=({rt_r:.1},{rt_g:.1},{rt_b:.1}))"
    );
    assert!(
        (lt_r + lt_g + lt_b) > (edge_r + edge_g + edge_b) * 2.5,
        "outer stone edges should sit in deep cool shadow relative to torchlight (edge=({edge_r:.1},{edge_g:.1},{edge_b:.1}))"
    );
    assert!(
        (lt_r + lt_g + lt_b) > (arch_r + arch_g + arch_b) * 2.5,
        "recessed central archway doorway should be deeply shadowed (arch=({arch_r:.1},{arch_g:.1},{arch_b:.1}))"
    );

    let mut unique_pixels = std::collections::HashSet::new();
    let mut min_luma = u16::MAX;
    let mut max_luma = 0u16;
    for pixel in frame_zero.as_chunks::<4>().0 {
        assert_eq!(pixel[3], 255);
        unique_pixels.insert(*pixel);
        let luma = u16::from(pixel[0]) + u16::from(pixel[1]) + u16::from(pixel[2]);
        min_luma = min_luma.min(luma);
        max_luma = max_luma.max(luma);
    }
    assert!(
        unique_pixels.len() > 64,
        "TorchlitDungeon should have rich masonry and firelight color depth, got {} unique colors",
        unique_pixels.len()
    );
    assert!(
        max_luma.saturating_sub(min_luma) > 180,
        "TorchlitDungeon should span deep dungeon shadows and hot flame cores (min={min_luma}, max={max_luma})"
    );

    let edge_dims = [
        (1, 1),
        (2, 2),
        (4, 32),
        (32, 32),
        (160, 18),
        (MAX_AMBIENT_WIDTH, 1),
        (MAX_AMBIENT_WIDTH, MAX_AMBIENT_HEIGHT),
    ];
    let wrap_phases = [0u64, 350, 3_599_999, 3_600_000, u64::MAX - 17, u64::MAX];
    for &(w, h) in &edge_dims {
        let bytes = w * h * 4;
        let mut buf = vec![0u8; bytes];
        for &phase_ms in &wrap_phases {
            assert_eq!(
                render_ambient_frame(AmbientPreset::TorchlitDungeon, w, h, phase_ms, &mut buf),
                Some(bytes)
            );
            let center_px =
                render_ambient_pixel(AmbientPreset::TorchlitDungeon, w / 2, h / 2, w, h, phase_ms);
            let off = ((h / 2) * w + (w / 2)) * 4;
            assert_eq!(&buf[off..off + 4], &center_px);
            assert_eq!(center_px[3], 255);
        }
    }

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
        render_ambient_frame_bgra(AmbientPreset::AuroraDrift, 1, 1, 0, &mut tiny),
        None
    );
    let mut ok = vec![0u8; 4];
    assert_eq!(
        render_ambient_frame_bgra(AmbientPreset::AuroraDrift, 0, 1, 0, &mut ok),
        None
    );
    assert_eq!(
        render_ambient_frame_bgra(AmbientPreset::AuroraDrift, 1, 0, 0, &mut ok),
        None
    );
    assert_eq!(
        render_ambient_frame_bgra(
            AmbientPreset::AuroraDrift,
            MAX_AMBIENT_WIDTH + 1,
            1,
            0,
            &mut vec![0u8; (MAX_AMBIENT_WIDTH + 1) * 4]
        ),
        None
    );
    assert_eq!(
        render_ambient_frame_bgra(
            AmbientPreset::AuroraDrift,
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
            AmbientPreset::AuroraDrift,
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
            AmbientPreset::AuroraDrift,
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
            AmbientPreset::AuroraDrift,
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
            AmbientPreset::AuroraDrift,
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
            AmbientPreset::AuroraDrift,
            4,
            2,
            0,
            &mut y_small,
            3,
            &mut c_small,
            4
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::AuroraDrift,
            4,
            2,
            0,
            &mut y_small,
            4,
            &mut c_small,
            3
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::AuroraDrift,
            4,
            2,
            0,
            &mut y_small[..7],
            4,
            &mut c_small,
            4
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::AuroraDrift,
            4,
            2,
            0,
            &mut y_small,
            4,
            &mut c_small[..3],
            4
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::AuroraDrift,
            MAX_AMBIENT_WIDTH + 2,
            2,
            0,
            &mut vec![0u8; (MAX_AMBIENT_WIDTH + 2) * 2],
            MAX_AMBIENT_WIDTH + 2,
            &mut vec![0u8; MAX_AMBIENT_WIDTH + 2],
            MAX_AMBIENT_WIDTH + 2
        ),
        None
    );
    assert_eq!(
        render_ambient_nv12_planes(
            AmbientPreset::AuroraDrift,
            2,
            MAX_AMBIENT_HEIGHT + 2,
            0,
            &mut [0u8; (MAX_AMBIENT_HEIGHT + 2) * 2],
            2,
            &mut [0u8; MAX_AMBIENT_HEIGHT + 2],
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
fn ambient_category_classifies_all_21_presets_and_round_trips_slugs() {
    assert_eq!(
        AmbientCategory::ALL,
        [
            AmbientCategory::Zen,
            AmbientCategory::Animation,
            AmbientCategory::Simulation,
        ]
    );
    assert_eq!(AmbientCategory::Zen.slug(), "zen");
    assert_eq!(AmbientCategory::Zen.label(), "Zen");
    assert_eq!(
        AmbientCategory::from_slug("zen"),
        Some(AmbientCategory::Zen)
    );
    assert_eq!(AmbientCategory::Animation.slug(), "animation");
    assert_eq!(AmbientCategory::Animation.label(), "Animation");
    assert_eq!(
        AmbientCategory::from_slug("animation"),
        Some(AmbientCategory::Animation)
    );
    assert_eq!(AmbientCategory::Simulation.slug(), "simulation");
    assert_eq!(AmbientCategory::Simulation.label(), "Simulation");
    assert_eq!(
        AmbientCategory::from_slug("simulation"),
        Some(AmbientCategory::Simulation)
    );
    assert_eq!(AmbientCategory::from_slug("unknown"), None);
    assert_eq!(AmbientCategory::from_slug(""), None);

    let expected_categories = [
        (AmbientPreset::AuroraDrift, AmbientCategory::Zen),
        (AmbientPreset::LiquidPlasma, AmbientCategory::Zen),
        (AmbientPreset::BreathingMoire, AmbientCategory::Zen),
        (AmbientPreset::LavaFlow, AmbientCategory::Zen),
        (AmbientPreset::Aquarium, AmbientCategory::Animation),
        (AmbientPreset::Space, AmbientCategory::Animation),
        (AmbientPreset::AssemblyLine, AmbientCategory::Animation),
        (AmbientPreset::CorridorCrawl, AmbientCategory::Animation),
        (AmbientPreset::TorchlitDungeon, AmbientCategory::Animation),
        (AmbientPreset::RainOnGlass, AmbientCategory::Zen),
        (AmbientPreset::KoiPond, AmbientCategory::Zen),
        (AmbientPreset::SolarEclipse, AmbientCategory::Zen),
        (AmbientPreset::NeonSkyline, AmbientCategory::Animation),
        (AmbientPreset::CampfireNight, AmbientCategory::Animation),
        (AmbientPreset::GameOfLife, AmbientCategory::Simulation),
        (AmbientPreset::BoidsFlock, AmbientCategory::Simulation),
        (AmbientPreset::Sandpile, AmbientCategory::Simulation),
        (AmbientPreset::WaveTank, AmbientCategory::Simulation),
        (
            AmbientPreset::ReactionDiffusion,
            AmbientCategory::Simulation,
        ),
        (AmbientPreset::AntColony, AmbientCategory::Simulation),
        (AmbientPreset::GravityOrbits, AmbientCategory::Simulation),
    ];

    assert_eq!(AmbientPreset::ALL.len(), 21);
    for (preset, expected_cat) in expected_categories {
        assert_eq!(preset.category(), expected_cat);
    }

    let zen_count = AmbientPreset::ALL
        .iter()
        .filter(|p| p.category() == AmbientCategory::Zen)
        .count();
    let animation_count = AmbientPreset::ALL
        .iter()
        .filter(|p| p.category() == AmbientCategory::Animation)
        .count();
    let simulation_count = AmbientPreset::ALL
        .iter()
        .filter(|p| p.category() == AmbientCategory::Simulation)
        .count();

    assert_eq!(zen_count, 7);
    assert_eq!(animation_count, 7);
    assert_eq!(simulation_count, 7);
}

#[test]
fn new_zen_and_animation_presets_render_animated_non_blank_frames_without_panics() {
    let new_presets = [
        AmbientPreset::RainOnGlass,
        AmbientPreset::KoiPond,
        AmbientPreset::SolarEclipse,
        AmbientPreset::NeonSkyline,
        AmbientPreset::CampfireNight,
    ];
    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let byte_len = width * height * 4;
    let mut frame_t0 = vec![0u8; byte_len];
    let mut frame_t0_repeat = vec![0u8; byte_len];
    let mut frame_t1 = vec![0u8; byte_len];
    let mut frame_t2 = vec![0u8; byte_len];

    for preset in new_presets {
        assert_eq!(
            render_ambient_frame(preset, width, height, 0, &mut frame_t0),
            Some(byte_len)
        );
        assert_eq!(
            render_ambient_frame(preset, width, height, 0, &mut frame_t0_repeat),
            Some(byte_len)
        );
        assert_eq!(
            frame_t0, frame_t0_repeat,
            "{preset:?} must render deterministically"
        );

        assert_eq!(
            render_ambient_frame(preset, width, height, 1_500, &mut frame_t1),
            Some(byte_len)
        );
        assert_eq!(
            render_ambient_frame(preset, width, height, 6_000, &mut frame_t2),
            Some(byte_len)
        );

        let changed_01 = frame_t0
            .as_chunks::<4>()
            .0
            .iter()
            .zip(frame_t1.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        let changed_12 = frame_t1
            .as_chunks::<4>()
            .0
            .iter()
            .zip(frame_t2.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            changed_01 > 0 && changed_12 > 0,
            "{preset:?} must animate across time (changed_01={changed_01}, changed_12={changed_12})"
        );

        let mut unique_rgb = std::collections::BTreeSet::new();
        for px in frame_t1.as_chunks::<4>().0 {
            assert_eq!(px[3], 255);
            unique_rgb.insert((px[0], px[1], px[2]));
        }
        assert!(
            unique_rgb.len() >= 32,
            "{preset:?} should render rich non-blank imagery, got {} unique colors",
            unique_rgb.len()
        );

        for (w, h, phase_ms) in [
            (1usize, 1usize, 0u64),
            (2, 2, 4_200),
            (MAX_AMBIENT_WIDTH, MAX_AMBIENT_HEIGHT, u64::MAX),
        ] {
            let mut edge_buf = vec![0u8; w * h * 4];
            assert_eq!(
                render_ambient_frame(preset, w, h, phase_ms, &mut edge_buf),
                Some(w * h * 4)
            );
            let px = render_ambient_pixel(preset, w / 2, h / 2, w, h, phase_ms);
            assert_eq!(px[3], 255);
        }
    }
}

#[test]
fn simulation_presets_render_animated_non_blank_non_stalling_frames_in_bgra_and_nv12() {
    let sim_presets = [
        AmbientPreset::GameOfLife,
        AmbientPreset::BoidsFlock,
        AmbientPreset::Sandpile,
        AmbientPreset::WaveTank,
        AmbientPreset::ReactionDiffusion,
        AmbientPreset::AntColony,
        AmbientPreset::GravityOrbits,
    ];
    let width = AMBIENT_FRAME_WIDTH;
    let height = AMBIENT_FRAME_HEIGHT;
    let byte_len = width * height * 4;
    let mut prev_frame = vec![0u8; byte_len];
    let mut curr_frame = vec![0u8; byte_len];
    let mut repeat_frame = vec![0u8; byte_len];
    let mut bgra_frame = vec![0u8; byte_len];
    let mut y_plane = vec![0u8; width * height];
    let mut cbcr_plane = vec![0u8; width * (height / 2)];

    let phases = [0u64, 500, 1_500, 6_000, 30_000, 120_000, 3_599_500];

    for preset in sim_presets {
        assert_eq!(preset.category(), AmbientCategory::Simulation);

        for (step_idx, &phase_ms) in phases.iter().enumerate() {
            assert_eq!(
                render_ambient_frame(preset, width, height, phase_ms, &mut curr_frame),
                Some(byte_len)
            );
            assert_eq!(
                render_ambient_frame(preset, width, height, phase_ms, &mut repeat_frame),
                Some(byte_len)
            );
            assert_eq!(
                curr_frame, repeat_frame,
                "{preset:?} must render deterministically at phase={phase_ms}"
            );
            assert_eq!(
                render_ambient_frame_bgra(preset, width, height, phase_ms, &mut bgra_frame),
                Some(byte_len)
            );
            for (rgba_px, bgra_px) in curr_frame
                .as_chunks::<4>()
                .0
                .iter()
                .zip(bgra_frame.as_chunks::<4>().0.iter())
            {
                assert_eq!(bgra_px, &[rgba_px[2], rgba_px[1], rgba_px[0], rgba_px[3]]);
            }
            assert_eq!(
                render_ambient_nv12_planes(
                    preset,
                    width,
                    height,
                    phase_ms,
                    &mut y_plane,
                    width,
                    &mut cbcr_plane,
                    width,
                ),
                Some(())
            );

            let mut unique_rgb = std::collections::BTreeSet::new();
            for px in curr_frame.as_chunks::<4>().0 {
                assert_eq!(px[3], 255);
                unique_rgb.insert((px[0], px[1], px[2]));
            }
            assert!(
                unique_rgb.len() >= 12,
                "{preset:?} stalled or went blank at phase={phase_ms}: only {} unique colors",
                unique_rgb.len()
            );

            if step_idx > 0 {
                let changed = prev_frame
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(curr_frame.as_chunks::<4>().0.iter())
                    .filter(|(a, b)| a != b)
                    .count();
                assert!(
                    changed > 0,
                    "{preset:?} froze between phases {} and {phase_ms}",
                    phases[step_idx - 1]
                );
            }
            prev_frame.copy_from_slice(&curr_frame);
        }

        for (w, h, phase_ms) in [
            (1usize, 1usize, 0u64),
            (2, 2, 4_200),
            (MAX_AMBIENT_WIDTH, MAX_AMBIENT_HEIGHT, u64::MAX),
        ] {
            let mut edge_buf = vec![0u8; w * h * 4];
            assert_eq!(
                render_ambient_frame(preset, w, h, phase_ms, &mut edge_buf),
                Some(w * h * 4)
            );
            let px = render_ambient_pixel(preset, w / 2, h / 2, w, h, phase_ms);
            assert_eq!(px[3], 255);
        }
    }
}

#[test]
fn ambient_state_falls_back_to_legacy_owo_mux_and_migrates_with_0700_0600() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new("ambient-migrate")?;
    let canonical = default_ambient_state_path(home.path());
    let legacy = home.path().join(owo_mux_core::LEGACY_AMBIENT_STATE_RELATIVE_PATH);

    let legacy_state = AmbientSliverState::new(true, AmbientPreset::LavaFlow);
    save_ambient_state_atomic(&legacy, &legacy_state)?;

    assert_eq!(load_ambient_state(&canonical)?, Some(legacy_state));

    let migrated_state = AmbientSliverState::new(false, AmbientPreset::Space);
    save_ambient_state_atomic(&canonical, &migrated_state)?;

    let owo_dir = home.path().join("Library/Application Support/owo");
    let mux_dir = owo_dir.join("mux");
    assert_eq!(fs::symlink_metadata(&owo_dir)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::symlink_metadata(&mux_dir)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::symlink_metadata(&canonical)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(load_ambient_state(&canonical)?, Some(migrated_state));
    Ok(())
}
