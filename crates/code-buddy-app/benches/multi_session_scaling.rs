//! Microbenchmark modeling 10 concurrent PTY producer threads (1 active + 9 background)
//! at 10 MB/s each feeding a shared bounded queue drained at 60 Hz (16 ms) vs 120 Hz (8.33 ms).

use std::fmt;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, TrySendError};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use code_buddy_app::GhosttyTerminalBackend;
use code_buddy_core::{CoreError, TerminalBackend, TerminalSize};

/// Total concurrent producer threads (index 0 is active; indices 1..10 are background).
const SESSION_COUNT: usize = 10;
/// Active session index whose delivery latency and viewport snapshots are tracked.
const ACTIVE_SESSION_IDX: usize = 0;
/// Target offered output rate per producer thread in bytes per second (10 MB/s).
const PRODUCER_BYTES_PER_SEC: u64 = 10_000_000;
/// Read chunk size per emitted event (8 KiB, matching `LocalPtySessionBackend::PTY_READ_BUFFER_BYTES`).
const CHUNK_BYTES: usize = 8 * 1024;
/// Shared bounded event queue depth (matching `LocalPtySessionBackend::MAX_QUEUED_PTY_EVENTS`).
const CHANNEL_CAPACITY: usize = 512;
/// Maximum queued chunks drained per UI poll tick (matching `LocalPtySessionBackend::MAX_EVENTS_PER_POLL`).
const MAX_EVENTS_PER_POLL: usize = 128;
/// Measurement window duration in milliseconds per consumer cadence.
const RUN_DURATION_MS: u64 = 1_500;
/// Standard terminal grid width in columns for each session backend.
const TERMINAL_COLS: u16 = 120;
/// Standard terminal grid height in rows for each session backend.
const TERMINAL_ROWS: u16 = 40;
/// Default monospace cell width in pixels.
const CELL_WIDTH_PX: u32 = 8;
/// Default monospace cell height in pixels.
const CELL_HEIGHT_PX: u32 = 19;
/// Bytes per mebibyte for aggregate MiB/s reporting.
const BYTES_PER_MIB: f64 = (1024 * 1024) as f64;
/// Consumer polling cadences compared: current 60 Hz (`16 ms`) vs ProMotion 120 Hz (`8.33 ms`).
const CONSUMER_CADENCES: [(&str, u64); 2] = [("60Hz (16.00ms)", 16_000), ("120Hz (8.33ms)", 8_333)];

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

/// Queued output chunk emitted by a producer thread with its emission timestamp.
struct TimedChunk {
    session_idx: usize,
    produced_at: Instant,
    payload: Vec<u8>,
}

/// Per-producer send/drop counters returned on thread join.
struct ProducerStats {
    session_idx: usize,
    sent_chunks: u64,
    dropped_chunks: u64,
}

/// Builds a reusable 8 KiB ANSI build-log chunk for producer threads.
fn build_chunk_template(session_idx: usize) -> Vec<u8> {
    let line = format!(
        "\x1b[38;2;122;184;255m[s{session_idx:02}]\x1b[0m compiling module_target_{session_idx:02} ok (elapsed 12ms)\r\n"
    );
    let line_bytes = line.as_bytes();
    let mut out = Vec::with_capacity(CHUNK_BYTES);
    while out.len() < CHUNK_BYTES {
        let take = (CHUNK_BYTES - out.len()).min(line_bytes.len());
        out.extend_from_slice(&line_bytes[..take]);
    }
    out
}

/// Computes the nearest-rank percentile (`pct` in `0..=100`) from a slice of `f64` samples.
fn percentile_f64(values: &[f64], pct: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (sorted.len().saturating_mul(pct)).div_ceil(100);
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

/// Runs one 10-producer multi-session scaling scenario at `tick_interval_us`.
fn run_cadence_scenario(label: &str, tick_interval_us: u64) -> Result<(), BenchError> {
    let size = TerminalSize::new(TERMINAL_COLS, TERMINAL_ROWS, CELL_WIDTH_PX, CELL_HEIGHT_PX)?;
    let mut terminals = Vec::with_capacity(SESSION_COUNT);
    for _ in 0..SESSION_COUNT {
        terminals.push(GhosttyTerminalBackend::new(size)?);
    }

    let (tx, rx) = mpsc::sync_channel::<TimedChunk>(CHANNEL_CAPACITY);
    let stop = Arc::new(AtomicBool::new(false));
    let start_barrier = Arc::new(Barrier::new(SESSION_COUNT + 1));
    let chunk_interval_ns =
        (CHUNK_BYTES as u128 * 1_000_000_000u128) / u128::from(PRODUCER_BYTES_PER_SEC);
    let chunk_interval_ns = u64::try_from(chunk_interval_ns)
        .map_err(|_| BenchError("chunk interval overflowed u64".to_string()))?;

    let mut handles = Vec::with_capacity(SESSION_COUNT);
    for session_idx in 0..SESSION_COUNT {
        let thread_tx = tx.clone();
        let thread_stop = Arc::clone(&stop);
        let thread_barrier = Arc::clone(&start_barrier);
        let template = build_chunk_template(session_idx);

        let handle = thread::Builder::new()
            .name(format!("bench-pty-{session_idx}"))
            .spawn(move || {
                thread_barrier.wait();
                let start = Instant::now();
                let mut sent_chunks = 0u64;
                let mut dropped_chunks = 0u64;
                let mut emitted = 0u64;

                while !thread_stop.load(Ordering::Relaxed) {
                    let next_emit_ns = emitted.saturating_mul(chunk_interval_ns);
                    let target = start + Duration::from_nanos(next_emit_ns);
                    let now = Instant::now();
                    if target > now {
                        let wait = target.saturating_duration_since(now);
                        if wait >= Duration::from_micros(250) {
                            thread::sleep(wait);
                        } else {
                            thread::yield_now();
                        }
                        continue;
                    }

                    let chunk = TimedChunk {
                        session_idx,
                        produced_at: Instant::now(),
                        payload: template.clone(),
                    };
                    match thread_tx.try_send(chunk) {
                        Ok(()) => sent_chunks = sent_chunks.saturating_add(1),
                        Err(TrySendError::Full(_)) => {
                            dropped_chunks = dropped_chunks.saturating_add(1);
                        }
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                    emitted = emitted.saturating_add(1);
                }

                ProducerStats {
                    session_idx,
                    sent_chunks,
                    dropped_chunks,
                }
            })
            .map_err(|err| BenchError(format!("failed to spawn producer {session_idx}: {err}")))?;
        handles.push(handle);
    }
    drop(tx);

    let tick_interval = Duration::from_micros(tick_interval_us);
    let run_duration = Duration::from_millis(RUN_DURATION_MS);

    start_barrier.wait();
    let run_start = Instant::now();
    let deadline = run_start + run_duration;

    let mut active_latencies_ms: Vec<f64> = Vec::with_capacity(4096);
    let mut processed_bytes = 0u64;
    let mut ticks = 0u64;
    let mut active_snapshots = 0u64;

    while Instant::now() < deadline {
        let tick_start = Instant::now();
        let mut active_dirty = false;

        for _ in 0..MAX_EVENTS_PER_POLL {
            match rx.try_recv() {
                Ok(chunk) => {
                    if let Some(terminal) = terminals.get_mut(chunk.session_idx) {
                        terminal.feed_bytes(&chunk.payload)?;
                        let _ = terminal.drain_events();
                    }
                    processed_bytes = processed_bytes.saturating_add(chunk.payload.len() as u64);
                    if chunk.session_idx == ACTIVE_SESSION_IDX {
                        let latency_ms = Instant::now()
                            .saturating_duration_since(chunk.produced_at)
                            .as_secs_f64()
                            * 1_000.0;
                        active_latencies_ms.push(latency_ms);
                        active_dirty = true;
                    }
                }
                Err(_) => break,
            }
        }

        if active_dirty && let Some(active_term) = terminals.get_mut(ACTIVE_SESSION_IDX) {
            let snap = active_term.snapshot()?;
            black_box(snap);
            active_snapshots = active_snapshots.saturating_add(1);
        }

        ticks = ticks.saturating_add(1);
        let next_tick = tick_start + tick_interval;
        let now = Instant::now();
        if next_tick > now {
            thread::sleep(next_tick.saturating_duration_since(now));
        }
    }

    stop.store(true, Ordering::Relaxed);
    let elapsed_secs = run_start.elapsed().as_secs_f64();

    // Drain any buffered chunks so producers never observe channel disconnect before stop flag.
    while rx.try_recv().is_ok() {}

    let mut active_dropped = 0u64;
    let mut bg_dropped = 0u64;
    let mut total_offered_chunks = 0u64;
    for handle in handles {
        let stats = handle
            .join()
            .map_err(|_| BenchError("producer thread terminated abnormally".to_string()))?;
        total_offered_chunks = total_offered_chunks
            .saturating_add(stats.sent_chunks)
            .saturating_add(stats.dropped_chunks);
        if stats.session_idx == ACTIVE_SESSION_IDX {
            active_dropped = active_dropped.saturating_add(stats.dropped_chunks);
        } else {
            bg_dropped = bg_dropped.saturating_add(stats.dropped_chunks);
        }
    }

    let processed_mib_s = (processed_bytes as f64 / BYTES_PER_MIB) / elapsed_secs;
    let offered_mib_s =
        ((total_offered_chunks as f64 * CHUNK_BYTES as f64) / BYTES_PER_MIB) / elapsed_secs;

    println!(
        "{:<16} {:>9.2} {:>9.2} {:>10.2} {:>10.2} {:>10} {:>10} {:>6}/{:<5}",
        label,
        percentile_f64(&active_latencies_ms, 50),
        percentile_f64(&active_latencies_ms, 99),
        processed_mib_s,
        offered_mib_s,
        active_dropped,
        bg_dropped,
        active_snapshots,
        ticks,
    );

    Ok(())
}

/// Runs both 60 Hz and 120 Hz multi-session scaling scenarios.
fn run() -> Result<(), BenchError> {
    println!(
        "=== multi_session_scaling ({SESSION_COUNT} producers @ 10 MB/s, queue={CHANNEL_CAPACITY}, batch={MAX_EVENTS_PER_POLL}, window={RUN_DURATION_MS}ms) ==="
    );
    println!(
        "{:<16} {:>9} {:>9} {:>10} {:>10} {:>10} {:>10} {:>12}",
        "cadence",
        "act_p50ms",
        "act_p99ms",
        "proc_MiB/s",
        "off_MiB/s",
        "act_drop",
        "bg_drop",
        "snaps/ticks"
    );

    for &(label, tick_us) in &CONSUMER_CADENCES {
        run_cadence_scenario(label, tick_us)?;
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("multi_session_scaling failed: {err}");
            ExitCode::FAILURE
        }
    }
}
