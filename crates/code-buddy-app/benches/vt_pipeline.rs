//! Microbenchmark for `GhosttyTerminalBackend::feed_bytes` and `OscSignalScanner::feed`
//! across 10 MiB synthetic ANSI build logs at 8 KiB and 64 KiB chunk sizes.

use std::fmt;
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use code_buddy_app::GhosttyTerminalBackend;
use code_buddy_core::{CoreError, OscSignalScanner, TerminalBackend, TerminalEvent, TerminalSize};

/// Total corpus payload size in bytes (10 MiB) per benchmark scenario.
const CORPUS_BYTES: usize = 10 * 1024 * 1024;
/// Chunk sizes exercised to compare local PTY 8 KiB reads against coalesced 64 KiB batches.
const CHUNK_SIZES: [usize; 2] = [8 * 1024, 64 * 1024];
/// Standard terminal grid width in columns for VT ingestion benchmarking.
const TERMINAL_COLS: u16 = 120;
/// Standard terminal grid height in rows for VT ingestion benchmarking.
const TERMINAL_ROWS: u16 = 40;
/// Default monospace cell width in pixels.
const CELL_WIDTH_PX: u32 = 8;
/// Default monospace cell height in pixels.
const CELL_HEIGHT_PX: u32 = 19;
/// Number of unmeasured warmup passes executed before collecting samples.
const WARMUP_ITERS: usize = 1;
/// Number of timed passes collected per scenario to compute median throughput.
const MEASURE_ITERS: usize = 3;
/// Bytes per mebibyte for MiB/s reporting.
const BYTES_PER_MIB: f64 = (1024 * 1024) as f64;
/// Bytes per kibibyte for ns/KiB reporting.
const BYTES_PER_KIB: f64 = 1024.0;

/// Error wrapper returned by benchmark helpers without panicking.
#[derive(Debug)]
struct BenchError(String);

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<CoreError> for BenchError {
    fn from(err: CoreError) -> Self {
        Self(err.to_string())
    }
}

/// Summary metrics for one `(stage, corpus, chunk_size)` benchmark cell.
struct PipelineMetrics {
    median_secs: f64,
    mib_per_sec: f64,
    ns_per_kib: f64,
    events_emitted: usize,
}

/// Builds a deterministic `CORPUS_BYTES` buffer by repeating `lines` until full.
fn build_corpus(lines: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(CORPUS_BYTES);
    let mut line_idx = 0usize;
    while out.len() < CORPUS_BYTES {
        if let Some(line) = lines.get(line_idx) {
            let remaining = CORPUS_BYTES - out.len();
            let take = remaining.min(line.len());
            out.extend_from_slice(&line[..take]);
        }
        line_idx = (line_idx + 1) % lines.len().max(1);
    }
    out
}

/// Builds the 10 MiB plain ASCII build log corpus.
fn build_plain_ascii_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 4] = [
        b"   Compiling code-buddy-core v0.1.0 (/Volumes/Tabletop/Office/code-buddy/crates/code-buddy-core)\r\n",
        b"   Compiling code-buddy-app v0.1.0 (/Volumes/Tabletop/Office/code-buddy/crates/code-buddy-app)\r\n",
        b"test cockpit_runtime::drains_batched_pty_chunks_in_order ... ok\r\n",
        b"    Finished `release` profile [optimized] target(s) in 4.18s\r\n",
    ];
    build_corpus(&LINES)
}

/// Builds the 10 MiB dense ANSI SGR (24-bit RGB + 256-color + attributes) build log corpus.
fn build_dense_sgr_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 4] = [
        b"\x1b[1;38;2;122;184;255m   Compiling\x1b[0m \x1b[38;5;252mcode-buddy-app\x1b[0m \x1b[2;38;2;148;163;184mv0.1.0\x1b[0m \x1b[38;2;110;231;183m[aarch64-apple-darwin]\x1b[0m\r\n",
        b"\x1b[1;38;2;251;191;36mwarning\x1b[0m[\x1b[38;2;248;113;113mclippy::perf\x1b[0m]: \x1b[4mcrates/code-buddy-app/src/terminal_canvas.rs:214:17\x1b[0m\r\n",
        b"  \x1b[38;2;96;165;250m|\x1b[0m \x1b[38;2;244;244;245mlet snapshot = backend.snapshot()?;\x1b[0m \x1b[38;2;167;139;250m// 120x40 grid\x1b[0m\r\n",
        b"\x1b[1;38;2;52;211;153m    Finished\x1b[0m \x1b[3;38;2;203;213;225mrelease\x1b[0m profile [optimized] in \x1b[1;38;2;250;204;21m3.92s\x1b[0m\r\n",
    ];
    build_corpus(&LINES)
}

/// Builds the 10 MiB mixed build log interleaved with OSC 7501, OSC 133, OSC 9;4, and BEL signals.
fn build_osc_signal_corpus() -> Vec<u8> {
    const LINES: [&[u8]; 6] = [
        b"\x1b]133;A\x07user@mini ~/code-buddy % \x1b]133;B\x07cargo test --workspace\r\n",
        b"\x1b]133;C\x07\x1b]7501;state=working:progress=25:msg=Y29tcGlsaW5nIGNyYXRlcw==\x1b\\   Compiling code-buddy-core v0.1.0\r\n",
        b"\x1b]9;4;1;50\x07\x1b[38;2;122;184;255mrunning 42 tests\x1b[0m across workspace crates\r\n",
        b"\x1b]7501;state=working:progress=75:msg=cnVubmluZyB0ZXN0cw==\x1b\\test terminal::snapshot_preserves_sgr ... ok\r\n",
        b"\x1b]7501;state=done:msg=YWxsIHRlc3RzIHBhc3NlZA==\x1b\\\x07\x1b]9;4;0\x07",
        b"\x1b]133;D;0\x07    Finished test suite in 1.12s\r\n",
    ];
    build_corpus(&LINES)
}

/// Computes the median of a non-empty ascending-sorted `f64` slice.
fn median_f64(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    let len = samples.len();
    if len == 0 {
        return 0.0;
    }
    if len % 2 == 1 {
        samples[len / 2]
    } else {
        (samples[len / 2 - 1] + samples[len / 2]) * 0.5
    }
}

/// Benchmarks `GhosttyTerminalBackend::feed_bytes` over `corpus` sliced into `chunk_size` writes.
fn bench_ghostty_feed(
    corpus: &[u8],
    chunk_size: usize,
    size: TerminalSize,
) -> Result<PipelineMetrics, BenchError> {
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

    let median_secs = median_f64(&mut durations);
    let mib_per_sec = (corpus.len() as f64 / BYTES_PER_MIB) / median_secs;
    let ns_per_kib = (median_secs * 1e9) / (corpus.len() as f64 / BYTES_PER_KIB);
    Ok(PipelineMetrics {
        median_secs,
        mib_per_sec,
        ns_per_kib,
        events_emitted: last_events,
    })
}

/// Benchmarks standalone `OscSignalScanner::feed` over `corpus` sliced into `chunk_size` writes.
fn bench_osc_scanner(corpus: &[u8], chunk_size: usize) -> PipelineMetrics {
    let mut durations = Vec::with_capacity(MEASURE_ITERS);
    let mut last_events = 0usize;

    for iter in 0..(WARMUP_ITERS + MEASURE_ITERS) {
        let mut scanner = OscSignalScanner::new();
        let mut events: Vec<TerminalEvent> = Vec::with_capacity(256);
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

    let median_secs = median_f64(&mut durations);
    let mib_per_sec = (corpus.len() as f64 / BYTES_PER_MIB) / median_secs;
    let ns_per_kib = (median_secs * 1e9) / (corpus.len() as f64 / BYTES_PER_KIB);
    PipelineMetrics {
        median_secs,
        mib_per_sec,
        ns_per_kib,
        events_emitted: last_events,
    }
}

/// Executes all `vt_pipeline` benchmark scenarios and prints a tabular summary.
fn run() -> Result<(), BenchError> {
    let size = TerminalSize::new(TERMINAL_COLS, TERMINAL_ROWS, CELL_WIDTH_PX, CELL_HEIGHT_PX)?;
    let corpora: [(&str, Vec<u8>); 3] = [
        ("plain_ascii", build_plain_ascii_corpus()),
        ("dense_sgr", build_dense_sgr_corpus()),
        ("osc_7501_133", build_osc_signal_corpus()),
    ];

    println!("=== vt_pipeline (10 MiB corpus, warmup={WARMUP_ITERS}, iters={MEASURE_ITERS}) ===");
    println!(
        "{:<18} {:<14} {:>8} {:>10} {:>10} {:>10} {:>10}",
        "stage", "corpus", "chunk", "median_ms", "MiB/s", "ns/KiB", "events"
    );

    for (corpus_name, corpus) in &corpora {
        for &chunk_size in &CHUNK_SIZES {
            let chunk_label = format!("{}KiB", chunk_size / 1024);

            let ghostty = bench_ghostty_feed(corpus, chunk_size, size)?;
            println!(
                "{:<18} {:<14} {:>8} {:>10.2} {:>10.2} {:>10.1} {:>10}",
                "ghostty_feed",
                corpus_name,
                chunk_label,
                ghostty.median_secs * 1_000.0,
                ghostty.mib_per_sec,
                ghostty.ns_per_kib,
                ghostty.events_emitted,
            );

            let scanner = bench_osc_scanner(corpus, chunk_size);
            println!(
                "{:<18} {:<14} {:>8} {:>10.2} {:>10.2} {:>10.1} {:>10}",
                "osc_scanner",
                corpus_name,
                chunk_label,
                scanner.median_secs * 1_000.0,
                scanner.mib_per_sec,
                scanner.ns_per_kib,
                scanner.events_emitted,
            );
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
