//! Microbenchmark for `GhosttyTerminalBackend::feed_bytes`, `OscSignalScanner::feed`,
//! `ArtifactStreamScanner::feed`, and `TmuxControlParser::feed` + `TmuxPassthroughUnwrapper::feed`
//! across 10 MiB synthetic corpora and repeated real Claude Code / agy captures at 8 KiB and 64 KiB chunk sizes.

mod common;

use std::error::Error;
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use common::{
    AGENT_CAPTURES, BYTES_PER_KIB, BYTES_PER_KIB_USIZE, BYTES_PER_MIB, DEFAULT_CELL_HEIGHT_PX,
    DEFAULT_CELL_WIDTH_PX, DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS, MIN_SAMPLES, MS_PER_SEC,
    NS_PER_SEC, WARMUP_ITERS, load_capture, percentile_f64,
};
use owo_mux_app::GhosttyTerminalBackend;
use owo_mux_core::{
    ArtifactStreamScanner, OscSignalScanner, RawArtifactCandidate, TerminalBackend, TerminalEvent,
    TerminalSize, TmuxControlEvent, TmuxControlParser, TmuxPassthroughUnwrapper,
};

/// Total corpus payload size in bytes (10 MiB) per benchmark scenario.
const CORPUS_BYTES: usize = 10 * 1024 * 1024;
/// Chunk sizes exercised to compare local PTY 8 KiB reads against coalesced 64 KiB batches.
const CHUNK_SIZES: [usize; 2] = [8 * BYTES_PER_KIB_USIZE, 64 * BYTES_PER_KIB_USIZE];
/// Number of timed passes collected per scenario to compute median throughput.
const MEASURE_ITERS: usize = MIN_SAMPLES;
/// Preallocated event buffer capacity for standalone `OscSignalScanner` passes.
const EVENT_VEC_CAPACITY: usize = 256;
/// Median percentile rank reported for throughput and latency.
const MEDIAN_PERCENTILE: usize = 50;

/// Summary metrics for one `(stage, corpus, chunk_size)` benchmark cell.
struct PipelineMetrics {
    /// Median wall-clock elapsed time in seconds for one 10 MiB pass.
    median_secs: f64,
    /// Median ingestion throughput in mebibytes per second.
    mib_per_sec: f64,
    /// Median ingestion latency in nanoseconds per kibibyte.
    ns_per_kib: f64,
    /// Total decoded events (`TerminalEvent` or `TmuxControlEvent`) parsed across the 10 MiB pass.
    events_emitted: usize,
    /// Raw timed pass durations in milliseconds.
    durations_ms: Vec<f64>,
}

/// Builds a deterministic corpus up to `CORPUS_BYTES` by repeating `lines`, optionally stopping on whole lines.
fn build_corpus(lines: &[&[u8]], truncate_last_line: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(CORPUS_BYTES);
    if lines.is_empty() {
        return out;
    }
    let mut line_idx = 0usize;
    while out.len() < CORPUS_BYTES {
        let line = lines[line_idx];
        if line.is_empty() {
            break;
        }
        let remaining = CORPUS_BYTES - out.len();
        if !truncate_last_line && line.len() > remaining {
            break;
        }
        let take = remaining.min(line.len());
        out.extend_from_slice(&line[..take]);
        line_idx = (line_idx + 1) % lines.len();
    }
    out
}

/// Builds the 10 MiB plain ASCII build log corpus.
fn build_plain_ascii_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 4] = [
        b"   Compiling owo-mux-core v0.1.0 (/workspace/owo-mux/crates/owo-mux-core)\r\n",
        b"   Compiling owo-mux-app v0.1.0 (/workspace/owo-mux/crates/owo-mux-app)\r\n",
        b"test cockpit_runtime::drains_batched_pty_chunks_in_order ... ok\r\n",
        b"    Finished `release` profile [optimized] target(s) in 4.18s\r\n",
    ];
    build_corpus(&LINES, true)
}

/// Builds the 10 MiB dense ANSI SGR (24-bit RGB + 256-color + attributes) build log corpus.
fn build_dense_sgr_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 4] = [
        b"\x1b[1;38;2;122;184;255m   Compiling\x1b[0m \x1b[38;5;252mowo-mux-app\x1b[0m \x1b[2;38;2;148;163;184mv0.1.0\x1b[0m \x1b[38;2;110;231;183m[aarch64-apple-darwin]\x1b[0m\r\n",
        b"\x1b[1;38;2;251;191;36mwarning\x1b[0m[\x1b[38;2;248;113;113mclippy::perf\x1b[0m]: \x1b[4mcrates/owo-mux-app/src/terminal_canvas.rs:214:17\x1b[0m\r\n",
        b"  \x1b[38;2;96;165;250m|\x1b[0m \x1b[38;2;244;244;245mlet snapshot = backend.snapshot()?;\x1b[0m \x1b[38;2;167;139;250m// 120x40 grid\x1b[0m\r\n",
        b"\x1b[1;38;2;52;211;153m    Finished\x1b[0m \x1b[3;38;2;203;213;225mrelease\x1b[0m profile [optimized] in \x1b[1;38;2;250;204;21m3.92s\x1b[0m\r\n",
    ];
    build_corpus(&LINES, true)
}

/// Builds the 10 MiB mixed build log interleaved with OSC 7501, OSC 133, OSC 9;4, and BEL signals.
fn build_osc_signal_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 6] = [
        b"\x1b]133;A\x07user@devbox ~/owo-mux % \x1b]133;B\x07cargo test --workspace\r\n",
        b"\x1b]133;C\x07\x1b]7501;state=working:progress=25:msg=Y29tcGlsaW5nIGNyYXRlcw==\x1b\\   Compiling owo-mux-core v0.1.0\r\n",
        b"\x1b]9;4;1;50\x07\x1b[38;2;122;184;255mrunning 42 tests\x1b[0m across workspace crates\r\n",
        b"\x1b]7501;state=working:progress=75:msg=cnVubmluZyB0ZXN0cw==\x1b\\test terminal::snapshot_preserves_sgr ... ok\r\n",
        b"\x1b]7501;state=done:msg=YWxsIHRlc3RzIHBhc3NlZA==\x1b\\\x07\x1b]9;4;0\x07",
        b"\x1b]133;D;0\x07    Finished test suite in 1.12s\r\n",
    ];
    build_corpus(&LINES, true)
}

/// Builds a 10 MiB `tmux -C` `%output` wire stream carrying plain ASCII build log lines and octal CRLF.
fn build_tmux_plain_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 4] = [
        b"%output %0    Compiling owo-mux-core v0.1.0 (/workspace/owo-mux/crates/owo-mux-core)\\015\\012\n",
        b"%output %0    Compiling owo-mux-app v0.1.0 (/workspace/owo-mux/crates/owo-mux-app)\\015\\012\n",
        b"%output %0 test cockpit_runtime::drains_batched_pty_chunks_in_order ... ok\\015\\012\n",
        b"%output %0     Finished release profile [optimized] target(s) in 4.18s\\015\\012\n",
    ];
    build_corpus(&LINES, false)
}

/// Builds a 10 MiB `tmux -C` `%output` wire stream carrying dense octal-escaped ANSI SGR and passthrough OSC frames.
fn build_tmux_mixed_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 4] = [
        b"%output %0 \\033[1;38;2;122;184;255m   Compiling\\033[0m \\033[38;5;252mowo-mux-app\\033[0m v0.1.0 [aarch64-apple-darwin]\\015\\012\n",
        b"%output %0 \\033[1;38;2;251;191;36mwarning\\033[0m[clippy::perf]: crates/owo-mux-app/src/terminal_canvas.rs:214:17\\015\\012\n",
        b"%extended-output %0 0 : \\033Ptmux;\\033\\033]7501;state=working:progress=50\\007\\033\\134running 42 tests across workspace\\015\\012\n",
        b"%output %0 \\033[1;38;2;52;211;153m    Finished\\033[0m release profile [optimized] in 3.92s\\015\\012\n",
    ];
    build_corpus(&LINES, false)
}

/// Builds a 10 MiB `tmux -C` wire stream carrying dense octal-escaped UTF-8 box-drawing and TUI chrome.
fn build_tmux_utf8_tui_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 4] = [
        b"%output %0 \\033[38;2;96;165;250m\\342\\225\\255\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\225\\256\\033[0m\\015\\012\n",
        b"%output %0 \\342\\224\\202 \\342\\234\\263 Agent Working \\342\\227\\217 \\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\210\\342\\226\\221\\342\\226\\221\\342\\226\\221\\342\\226\\221 75% \\342\\224\\202\\015\\012\n",
        b"%extended-output %0 0 : \\342\\224\\202 \\342\\235\\257 cargo test --workspace \\342\\234\\223 \\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200 \\342\\224\\202\\015\\012\n",
        b"%output %0 \\033[38;2;96;165;250m\\342\\225\\260\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\225\\257\\033[0m\\015\\012\n",
    ];
    build_corpus(&LINES, false)
}

/// Builds a 10 MiB realistic coding-agent build log with sparse HTML artifact path discoveries (~0.4% of lines).
fn build_artifact_sparse_corpus() -> Vec<u8> {
    /// Representative non-artifact build and test log lines repeated between sparse artifact emissions.
    const NORMAL_LINES: [&[u8]; 4] = [
        b"\x1b[1;38;2;122;184;255m   Compiling\x1b[0m \x1b[38;5;252mowo-mux-core\x1b[0m v0.1.0 (/workspace/repo/crates/owo-mux-core)\r\n",
        b"test palette::fuzzy_match_prefers_basename_matches ... ok\r\n",
        b"\x1b[38;2;148;163;184mrunning 128 tests\x1b[0m across workspace targets with zero warnings\r\n",
        b"    Finished `release` profile [optimized] target(s) in 3.84s\r\n",
    ];
    /// Synthetic HTML artifact line emitted periodically to exercise exact match extraction.
    const ARTIFACT_LINE: &[u8] =
        b"\x1b[32mSaved report:\x1b[0m /workspace/repo/artifacts/perf-report.html\r\n";
    /// Interval between emitted artifact lines (1 in 256 lines approximates realistic agent output).
    const NORMAL_LINES_PER_ARTIFACT: usize = 256;

    let mut out = Vec::with_capacity(CORPUS_BYTES);
    let mut line_idx = 0usize;
    while out.len() < CORPUS_BYTES {
        let line = if line_idx.is_multiple_of(NORMAL_LINES_PER_ARTIFACT) && line_idx > 0 {
            ARTIFACT_LINE
        } else {
            NORMAL_LINES[line_idx % NORMAL_LINES.len()]
        };
        let remaining = CORPUS_BYTES - out.len();
        let take = remaining.min(line.len());
        out.extend_from_slice(&line[..take]);
        line_idx += 1;
    }
    out
}

/// Computes `PipelineMetrics` from recorded pass durations and corpus byte length.
fn summarize_pipeline(
    durations: &[f64],
    corpus_len: usize,
    events_emitted: usize,
) -> PipelineMetrics {
    let median_secs = percentile_f64(durations, MEDIAN_PERCENTILE).max(f64::EPSILON);
    let mib_per_sec = (corpus_len as f64 / BYTES_PER_MIB) / median_secs;
    let ns_per_kib = (median_secs * NS_PER_SEC) / (corpus_len as f64 / BYTES_PER_KIB);
    PipelineMetrics {
        median_secs,
        mib_per_sec,
        ns_per_kib,
        events_emitted,
        durations_ms: durations.iter().map(|secs| secs * MS_PER_SEC).collect(),
    }
}

/// Benchmarks `GhosttyTerminalBackend::feed_bytes` over `corpus` sliced into `chunk_size` writes.
fn bench_ghostty_feed(
    corpus: &[u8],
    chunk_size: usize,
    size: TerminalSize,
) -> Result<PipelineMetrics, Box<dyn Error>> {
    let mut durations = Vec::with_capacity(MEASURE_ITERS);
    let mut last_events = 0usize;

    for iter in 0..(WARMUP_ITERS + MEASURE_ITERS) {
        let mut backend = GhosttyTerminalBackend::new(size)?;
        let mut total_events = 0usize;
        let start = Instant::now();
        for chunk in corpus.chunks(chunk_size) {
            backend.feed_bytes(black_box(chunk))?;
            total_events += backend.drain_events().len();
        }
        let elapsed = start.elapsed().as_secs_f64();
        black_box(total_events);
        last_events = total_events;
        if iter >= WARMUP_ITERS {
            durations.push(elapsed);
        }
    }

    Ok(summarize_pipeline(&durations, corpus.len(), last_events))
}

/// Benchmarks standalone `OscSignalScanner::feed` over `corpus` sliced into `chunk_size` writes.
fn bench_osc_scanner(corpus: &[u8], chunk_size: usize) -> PipelineMetrics {
    let mut durations = Vec::with_capacity(MEASURE_ITERS);
    let mut last_events = 0usize;

    for iter in 0..(WARMUP_ITERS + MEASURE_ITERS) {
        let mut scanner = OscSignalScanner::new();
        let mut events: Vec<TerminalEvent> = Vec::with_capacity(EVENT_VEC_CAPACITY);
        let mut total_events = 0usize;
        let start = Instant::now();
        for chunk in corpus.chunks(chunk_size) {
            events.clear();
            scanner.feed(black_box(chunk), &mut events);
            total_events += events.len();
        }
        let elapsed = start.elapsed().as_secs_f64();
        black_box(total_events);
        last_events = total_events;
        if iter >= WARMUP_ITERS {
            durations.push(elapsed);
        }
    }

    summarize_pipeline(&durations, corpus.len(), last_events)
}

/// Benchmarks standalone `ArtifactStreamScanner::feed` over `corpus` sliced into `chunk_size` writes.
fn bench_artifact_scanner(corpus: &[u8], chunk_size: usize) -> PipelineMetrics {
    let mut durations = Vec::with_capacity(MEASURE_ITERS);
    let mut last_events = 0usize;

    for iter in 0..(WARMUP_ITERS + MEASURE_ITERS) {
        let mut scanner = ArtifactStreamScanner::new();
        let mut candidates: Vec<RawArtifactCandidate> = Vec::with_capacity(EVENT_VEC_CAPACITY);
        let mut total_events = 0usize;
        let start = Instant::now();
        for chunk in corpus.chunks(chunk_size) {
            candidates.clear();
            scanner.feed(black_box(chunk), &mut candidates);
            total_events += candidates.len();
        }
        candidates.clear();
        scanner.flush_pending(&mut candidates);
        total_events += candidates.len();
        let elapsed = start.elapsed().as_secs_f64();
        black_box(total_events);
        last_events = total_events;
        if iter >= WARMUP_ITERS {
            durations.push(elapsed);
        }
    }

    summarize_pipeline(&durations, corpus.len(), last_events)
}

/// Benchmarks `TmuxControlParser::feed` + `TmuxPassthroughUnwrapper::feed` over a `tmux -C` wire corpus.
fn bench_tmux_ingest(corpus: &[u8], chunk_size: usize) -> Result<PipelineMetrics, Box<dyn Error>> {
    let mut durations = Vec::with_capacity(MEASURE_ITERS);
    let mut last_events = 0usize;

    for iter in 0..(WARMUP_ITERS + MEASURE_ITERS) {
        let mut parser = TmuxControlParser::new();
        let mut unwrapper = TmuxPassthroughUnwrapper::new();
        let mut total_events = 0usize;
        let mut total_bytes = 0usize;
        let start = Instant::now();
        for chunk in corpus.chunks(chunk_size) {
            let events = parser.feed(black_box(chunk))?;
            total_events += events.len();
            for event in events {
                if let TmuxControlEvent::Output { bytes, .. }
                | TmuxControlEvent::ExtendedOutput { bytes, .. } = event
                {
                    let unwrapped = unwrapper.feed(bytes);
                    total_bytes += unwrapped.len();
                }
            }
        }
        let elapsed = start.elapsed().as_secs_f64();
        black_box((total_events, total_bytes));
        last_events = total_events;
        if iter >= WARMUP_ITERS {
            durations.push(elapsed);
        }
    }

    Ok(summarize_pipeline(&durations, corpus.len(), last_events))
}

/// Prints one table row for `metrics` and records its samples as `vt_pipeline/<stage>/<corpus>/<chunk>`.
fn report(
    stage: &str,
    corpus: &str,
    chunk_label: &str,
    metrics: &PipelineMetrics,
) -> Result<(), Box<dyn Error>> {
    println!(
        "{:<18} {:<14} {:>8} {:>10.2} {:>10.2} {:>10.1} {:>10}",
        stage,
        corpus,
        chunk_label,
        metrics.median_secs * MS_PER_SEC,
        metrics.mib_per_sec,
        metrics.ns_per_kib,
        metrics.events_emitted,
    );
    common::record(
        &cell_id(stage, corpus, chunk_label),
        "ms",
        &metrics.durations_ms,
    )
}

/// Stable metric id for one benchmark cell.
fn cell_id(stage: &str, corpus: &str, chunk_label: &str) -> String {
    format!("vt_pipeline/{stage}/{corpus}/{chunk_label}")
}

/// Executes all `vt_pipeline` benchmark scenarios and prints a tabular summary.
fn run() -> Result<(), Box<dyn Error>> {
    common::init()?;
    let size = TerminalSize::new(
        DEFAULT_TERMINAL_COLS,
        DEFAULT_TERMINAL_ROWS,
        DEFAULT_CELL_WIDTH_PX,
        DEFAULT_CELL_HEIGHT_PX,
    )?;
    let mut corpora: Vec<(&str, Vec<u8>)> = vec![
        ("plain_ascii", build_plain_ascii_corpus()),
        ("dense_sgr", build_dense_sgr_corpus()),
        ("osc_7501_133", build_osc_signal_corpus()),
    ];
    for name in AGENT_CAPTURES {
        let capture = load_capture(name)?;
        corpora.push((name, build_corpus(&[capture.as_slice()], true)));
    }
    let tmux_corpora: [(&str, Vec<u8>); 3] = [
        ("tmux_plain", build_tmux_plain_corpus()),
        ("tmux_mixed", build_tmux_mixed_corpus()),
        ("tmux_utf8_tui", build_tmux_utf8_tui_corpus()),
    ];

    println!("=== vt_pipeline (10 MiB corpus, warmup={WARMUP_ITERS}, iters={MEASURE_ITERS}) ===");
    println!(
        "{:<18} {:<14} {:>8} {:>10} {:>10} {:>10} {:>10}",
        "stage", "corpus", "chunk", "median_ms", "MiB/s", "ns/KiB", "events"
    );

    for (corpus_name, corpus) in &corpora {
        for &chunk_size in &CHUNK_SIZES {
            let chunk_label = format!("{}KiB", chunk_size / BYTES_PER_KIB_USIZE);
            if common::selected(&cell_id("ghostty_feed", corpus_name, &chunk_label)) {
                let ghostty = bench_ghostty_feed(corpus, chunk_size, size)?;
                report("ghostty_feed", corpus_name, &chunk_label, &ghostty)?;
            }
            if common::selected(&cell_id("osc_scanner", corpus_name, &chunk_label)) {
                let scanner = bench_osc_scanner(corpus, chunk_size);
                report("osc_scanner", corpus_name, &chunk_label, &scanner)?;
            }
            if common::selected(&cell_id("artifact_scanner", corpus_name, &chunk_label)) {
                let artifact = bench_artifact_scanner(corpus, chunk_size);
                report("artifact_scanner", corpus_name, &chunk_label, &artifact)?;
            }
        }
    }

    let artifact_sparse = build_artifact_sparse_corpus();
    for &chunk_size in &CHUNK_SIZES {
        let chunk_label = format!("{}KiB", chunk_size / BYTES_PER_KIB_USIZE);
        if common::selected(&cell_id("artifact_scanner", "artifact_mix", &chunk_label)) {
            let artifact = bench_artifact_scanner(&artifact_sparse, chunk_size);
            report("artifact_scanner", "artifact_mix", &chunk_label, &artifact)?;
        }
    }

    for (corpus_name, corpus) in &tmux_corpora {
        for &chunk_size in &CHUNK_SIZES {
            let chunk_label = format!("{}KiB", chunk_size / BYTES_PER_KIB_USIZE);
            if common::selected(&cell_id("tmux_ingest", corpus_name, &chunk_label)) {
                let tmux = bench_tmux_ingest(corpus, chunk_size)?;
                report("tmux_ingest", corpus_name, &chunk_label, &tmux)?;
            }
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("vt_pipeline benchmark failed: {err}");
            ExitCode::FAILURE
        }
    }
}
