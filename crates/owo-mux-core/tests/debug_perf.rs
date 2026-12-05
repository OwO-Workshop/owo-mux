use std::time::{Duration, Instant};

use owo_mux_core::{
    DEBUG_FRAME_RING_CAPACITY, DEBUG_HUD_BAR_COUNT, DEBUG_HUD_REFRESH_INTERVAL_MS,
    ECHO_LATENCY_MAX_SAMPLE, ECHO_LATENCY_RING_CAPACITY, EchoLatencyEstimator, EchoLatencySummary,
    FRAME_TIME_GOOD_MAX_MS, FRAME_TIME_WARN_MAX_MS, FrameTimeTier, FrameTimingBar,
    FrameTimingRingBuffer, PtyThroughputTracker, SimTerminalBackend, TerminalBackend, TerminalSize,
    debug_hud_next_deadline_ms, frame_time_tier, is_echo_probe_input, run_debug_benchmark_suite,
};

/// Builds the 120x40 simulated terminal the suite feeds in tests.
fn sim_terminal() -> Result<SimTerminalBackend, Box<dyn std::error::Error>> {
    Ok(SimTerminalBackend::new(TerminalSize::new(120, 40, 8, 19)?))
}

#[test]
fn frame_time_tier_classifies_exact_boundaries_and_non_finite_values() {
    assert_eq!(frame_time_tier(0.0), FrameTimeTier::Good);
    assert_eq!(frame_time_tier(4.2), FrameTimeTier::Good);
    assert_eq!(
        frame_time_tier(FRAME_TIME_GOOD_MAX_MS - 0.01),
        FrameTimeTier::Good
    );
    assert_eq!(frame_time_tier(FRAME_TIME_GOOD_MAX_MS), FrameTimeTier::Warn);
    assert_eq!(frame_time_tier(12.5), FrameTimeTier::Warn);
    assert_eq!(frame_time_tier(FRAME_TIME_WARN_MAX_MS), FrameTimeTier::Warn);
    assert_eq!(
        frame_time_tier(FRAME_TIME_WARN_MAX_MS + 0.01),
        FrameTimeTier::Slow
    );
    assert_eq!(frame_time_tier(33.3), FrameTimeTier::Slow);
    assert_eq!(frame_time_tier(f32::NAN), FrameTimeTier::Good);
    assert_eq!(frame_time_tier(f32::INFINITY), FrameTimeTier::Slow);
    assert_eq!(FrameTimeTier::Good.as_str(), "good");
    assert_eq!(FrameTimeTier::Warn.as_str(), "warn");
    assert_eq!(FrameTimeTier::Slow.as_str(), "slow");
}

#[test]
fn ring_buffer_empty_and_single_sample_statistics_are_exact() {
    let mut ring = FrameTimingRingBuffer::new();
    assert!(ring.is_empty());
    assert_eq!(ring.len(), 0);
    assert!(ring.samples_ms().is_empty());
    assert!(ring.recent_bars(DEBUG_HUD_BAR_COUNT).is_empty());

    let empty = ring.summary();
    assert_eq!(empty.sample_count, 0);
    assert_eq!(empty.fps, 0.0);
    assert_eq!(empty.last_ms, 0.0);
    assert_eq!(empty.min_ms, 0.0);
    assert_eq!(empty.avg_ms, 0.0);
    assert_eq!(empty.p95_ms, 0.0);
    assert_eq!(empty.p99_ms, 0.0);

    ring.record_frame_us(8_000);
    assert!(!ring.is_empty());
    assert_eq!(ring.len(), 1);
    let one = ring.summary();
    assert_eq!(one.sample_count, 1);
    assert!((one.last_ms - 8.0).abs() < 0.001);
    assert!((one.min_ms - 8.0).abs() < 0.001);
    assert!((one.avg_ms - 8.0).abs() < 0.001);
    assert!((one.p95_ms - 8.0).abs() < 0.001);
    assert!((one.p99_ms - 8.0).abs() < 0.001);
    assert!((one.fps - 125.0).abs() < 0.05);
}

#[test]
fn ring_buffer_wraps_at_120_frames_and_computes_accurate_percentiles_and_order() {
    let mut ring = FrameTimingRingBuffer::new();
    assert_eq!(DEBUG_FRAME_RING_CAPACITY, 120);

    for i in 1..=150u32 {
        ring.record_frame_us(i * 100);
    }

    assert_eq!(ring.len(), 120);
    let samples = ring.samples_ms();
    assert_eq!(samples.len(), 120);
    assert!((samples[0] - 3.1).abs() < 0.001);
    assert!((samples[119] - 15.0).abs() < 0.001);

    let summary = ring.summary();
    assert_eq!(summary.sample_count, 120);
    assert!((summary.last_ms - 15.0).abs() < 0.001);
    assert!((summary.min_ms - 3.1).abs() < 0.001);
    let expected_avg_ms = ((31 + 150) as f32) / 2.0 * 0.1;
    assert!((summary.avg_ms - expected_avg_ms).abs() < 0.01);
    assert!((summary.fps - (1_000.0 / expected_avg_ms)).abs() < 0.1);
    assert!((summary.p95_ms - 14.4).abs() < 0.01);
    assert!((summary.p99_ms - 14.9).abs() < 0.01);

    let bars = ring.recent_bars(50);
    assert_eq!(bars.len(), 50);
    assert!((bars[0].duration_ms - 10.1).abs() < 0.01);
    assert!((bars[49].duration_ms - 15.0).abs() < 0.01);
    assert_eq!(bars[49].tier, FrameTimeTier::Warn);
    assert!(bars[49].normalized_height > 0.5 && bars[49].normalized_height <= 1.0);

    ring.clear();
    assert!(ring.is_empty());
    assert_eq!(ring.summary().sample_count, 0);
}

#[test]
fn frame_timing_bar_clamps_degenerate_and_large_durations() {
    let zero = FrameTimingBar::from_ms(0.0);
    assert_eq!(zero.tier, FrameTimeTier::Good);
    assert!(zero.normalized_height >= 0.08);

    let huge = FrameTimingBar::from_ms(99.0);
    assert_eq!(huge.tier, FrameTimeTier::Slow);
    assert_eq!(huge.normalized_height, 1.0);
}

#[test]
fn pty_throughput_tracker_accumulates_rolling_1s_window_and_expires_idle() {
    let mut tracker = PtyThroughputTracker::new();
    assert_eq!(tracker.throughput_kb_per_sec(1_000), 0.0);
    assert_eq!(tracker.last_vt_parse_us(), 0);

    tracker.record_chunk(2_048, 145, 1_000);
    tracker.record_chunk(3_072, 210, 1_450);
    assert_eq!(tracker.last_vt_parse_us(), 210);
    assert!((tracker.throughput_kb_per_sec(1_500) - 5.0).abs() < 0.001);

    assert!((tracker.throughput_kb_per_sec(2_100) - 3.0).abs() < 0.001);
    assert_eq!(tracker.throughput_kb_per_sec(3_000), 0.0);

    tracker.clear();
    assert_eq!(tracker.last_vt_parse_us(), 0);
    assert_eq!(tracker.throughput_kb_per_sec(1_500), 0.0);
}

#[test]
fn debug_hud_timer_is_strictly_zero_hz_unless_debug_hud_and_window_are_all_active() {
    assert_eq!(
        debug_hud_next_deadline_ms(false, true, true, DEBUG_HUD_REFRESH_INTERVAL_MS, 5_000),
        None
    );
    assert_eq!(
        debug_hud_next_deadline_ms(true, false, true, DEBUG_HUD_REFRESH_INTERVAL_MS, 5_000),
        None
    );
    assert_eq!(
        debug_hud_next_deadline_ms(true, true, false, DEBUG_HUD_REFRESH_INTERVAL_MS, 5_000),
        None
    );
    assert_eq!(debug_hud_next_deadline_ms(true, true, true, 0, 5_000), None);
    assert_eq!(
        debug_hud_next_deadline_ms(true, true, true, DEBUG_HUD_REFRESH_INTERVAL_MS, 5_000),
        Some(5_000 + DEBUG_HUD_REFRESH_INTERVAL_MS)
    );
}

#[test]
fn debug_benchmark_suite_runs_all_four_workloads_and_serializes_clean_json()
-> Result<(), Box<dyn std::error::Error>> {
    let mut vt = sim_terminal()?;
    let report = run_debug_benchmark_suite(&mut vt);
    assert_eq!(report.results.len(), 4);
    assert!(report.total_elapsed_ms.is_finite());
    assert!(report.total_elapsed_ms >= 0.0);

    let names: Vec<&str> = report.results.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "vt_parse_throughput",
            "palette_fuzzy_rank",
            "ambient_frame_render",
            "status_bar_projection",
        ]
    );

    for metric in &report.results {
        assert!(!metric.value_label.is_empty());
        assert!(metric.budget_us > 0);
    }

    let json = report.to_json();
    let results_array = json.get("results").and_then(|v| v.as_array());
    assert_eq!(results_array.map(<[_]>::len), Some(4));
    assert!(json.get("total_elapsed_ms").is_some());
    assert!(json.get("all_passed").and_then(|v| v.as_bool()).is_some());
    Ok(())
}

#[test]
fn vt_parse_throughput_feeds_the_corpus_through_the_terminal_backend()
-> Result<(), Box<dyn std::error::Error>> {
    let mut vt = sim_terminal()?;
    let report = run_debug_benchmark_suite(&mut vt);
    let vt_metric = report.results.first().map(|m| m.name.as_str());
    assert_eq!(vt_metric, Some("vt_parse_throughput"));

    let snapshot = vt.snapshot()?;
    let parsed_corpus = (0..usize::from(snapshot.rows)).any(|row| {
        snapshot
            .row_text_trimmed(row)
            .contains("Finished test suite")
    });
    assert!(
        parsed_corpus,
        "vt_parse_throughput never wrote the corpus into the terminal grid"
    );
    assert!(
        vt.drain_events().is_empty(),
        "suite must drain the terminal events it produced"
    );
    Ok(())
}

#[test]
fn echo_latency_estimator_is_empty_until_an_input_gets_its_first_output() {
    let t0 = Instant::now();
    let mut echo = EchoLatencyEstimator::new();
    assert_eq!(echo.summary(), None);
    echo.record_output(t0);
    assert_eq!(
        echo.summary(),
        None,
        "output with no pending input is not a sample"
    );
    echo.record_input(t0);
    assert_eq!(echo.summary(), None, "pending input alone is not a sample");
    echo.record_output(t0 + Duration::from_millis(42));
    assert_eq!(
        echo.summary(),
        Some(EchoLatencySummary {
            sample_count: 1,
            p50: Duration::from_millis(42),
            p90: Duration::from_millis(42),
        })
    );
    echo.record_output(t0 + Duration::from_millis(90));
    assert_eq!(
        echo.summary().map(|s| s.sample_count),
        Some(1),
        "second output chunk does not re-close"
    );
}

#[test]
fn echo_latency_estimator_times_from_the_first_unanswered_input() {
    let t0 = Instant::now();
    let mut echo = EchoLatencyEstimator::new();
    echo.record_input(t0);
    echo.record_input(t0 + Duration::from_millis(10));
    echo.record_input(t0 + Duration::from_millis(20));
    echo.record_output(t0 + Duration::from_millis(50));
    assert_eq!(
        echo.summary().map(|s| s.p50),
        Some(Duration::from_millis(50))
    );
}

#[test]
fn echo_latency_estimator_drops_inputs_that_never_echo() {
    let t0 = Instant::now();
    let mut echo = EchoLatencyEstimator::new();
    echo.record_input(t0);
    echo.record_output(t0 + ECHO_LATENCY_MAX_SAMPLE + Duration::from_millis(1));
    assert_eq!(echo.summary(), None);
    echo.record_input(t0 + Duration::from_secs(10));
    echo.record_output(t0 + Duration::from_secs(10) + ECHO_LATENCY_MAX_SAMPLE);
    assert_eq!(
        echo.summary().map(|s| s.p50),
        Some(ECHO_LATENCY_MAX_SAMPLE),
        "the bound is inclusive"
    );
}

#[test]
fn echo_latency_estimator_restamps_an_input_that_never_echoed() {
    let t0 = Instant::now();
    let mut echo = EchoLatencyEstimator::new();
    echo.record_input(t0);
    let retyped = t0 + ECHO_LATENCY_MAX_SAMPLE + Duration::from_secs(60);
    echo.record_input(retyped);
    echo.record_output(retyped + Duration::from_millis(30));
    assert_eq!(
        echo.summary().map(|s| s.p50),
        Some(Duration::from_millis(30))
    );
}

#[test]
fn echo_probe_input_is_plain_typing_not_escape_sequences() {
    assert!(is_echo_probe_input(b"a"));
    assert!(is_echo_probe_input(b"\r"));
    assert!(is_echo_probe_input(b"\x7f"));
    assert!(is_echo_probe_input("é".as_bytes()));
    assert!(!is_echo_probe_input(b""));
    assert!(!is_echo_probe_input(b"\x1b[?62;22c"), "DA reply");
    assert!(
        !is_echo_probe_input(b"\x1b[12;40R"),
        "cursor position report"
    );
    assert!(!is_echo_probe_input(b"\x1b[I"), "focus in");
    assert!(
        !is_echo_probe_input(b"\x1b[200~paste\x1b[201~"),
        "bracketed paste"
    );
    assert!(!is_echo_probe_input(b"\x1b[A"), "arrow key");
}

#[test]
fn echo_latency_estimator_keeps_a_rolling_window_with_nearest_rank_percentiles() {
    let t0 = Instant::now();
    let mut echo = EchoLatencyEstimator::new();
    let sample = |echo: &mut EchoLatencyEstimator, start_ms: u64, latency_ms: u64| {
        let at = t0 + Duration::from_millis(start_ms);
        echo.record_input(at);
        echo.record_output(at + Duration::from_millis(latency_ms));
    };
    for ms in 1..=10 {
        sample(&mut echo, ms * 1_000, ms * 10);
    }
    assert_eq!(
        echo.summary(),
        Some(EchoLatencySummary {
            sample_count: 10,
            p50: Duration::from_millis(50),
            p90: Duration::from_millis(90),
        })
    );
    let window_start = 100_000;
    for ms in 0..ECHO_LATENCY_RING_CAPACITY as u64 {
        sample(&mut echo, window_start + ms * 1_000, 500);
    }
    assert_eq!(
        echo.summary(),
        Some(EchoLatencySummary {
            sample_count: ECHO_LATENCY_RING_CAPACITY,
            p50: Duration::from_millis(500),
            p90: Duration::from_millis(500),
        }),
        "old samples roll out of the window"
    );
}
