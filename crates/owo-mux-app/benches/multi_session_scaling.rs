//! Microbenchmark modeling 10 concurrent PTY producer threads (1 active + 9 background)
//! at 10 MB/s each feeding per-session 64 KiB bounded queues with active-session priority
//! drain and chunk coalescing at 60 Hz (16 ms) vs 120 Hz (8.33 ms).

mod common;

use std::error::Error;
use std::hint::black_box;
use std::io;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TrySendError};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use common::{
    BYTES_PER_KIB_USIZE, BYTES_PER_MIB, DEFAULT_CELL_HEIGHT_PX, DEFAULT_CELL_WIDTH_PX,
    DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS, MS_PER_SEC, NS_PER_SEC_U128, WARMUP_ITERS,
    percentile_f64,
};
use owo_mux_app::{GhosttyTerminalBackend, ThreadQosClass, apply_thread_qos};
use owo_mux_core::{TerminalBackend, TerminalSize};

/// Total concurrent producer threads (index 0 is active; indices 1..10 are background).
const SESSION_COUNT: usize = 10;
/// Active session index whose delivery latency and viewport snapshots are tracked.
const ACTIVE_SESSION_IDX: usize = 0;
/// Target offered output rate per producer thread in bytes per second (10 MB/s).
const PRODUCER_BYTES_PER_SEC: u64 = 10_000_000;
/// Read chunk size per emitted event (64 KiB, matching `LocalPtySessionBackend::PTY_READ_BUFFER_BYTES`).
const CHUNK_BYTES: usize = 64 * BYTES_PER_KIB_USIZE;
/// Per-session bounded event queue depth (matching `LocalPtySessionBackend::MAX_QUEUED_CHUNKS_PER_SESSION`).
const CHANNEL_CAPACITY_PER_SESSION: usize = 128;
/// Maximum active-session chunks drained and coalesced per UI poll tick.
const MAX_ACTIVE_CHUNKS_PER_POLL: usize = 64;
/// Maximum combined background-session chunks drained per UI poll tick.
const MAX_BG_CHUNKS_PER_POLL: usize = 64;
/// Measurement window duration in milliseconds per consumer cadence.
const RUN_DURATION_MS: u64 = 1_500;
/// Minimum remaining producer wait in microseconds worth sleeping rather than yielding.
const MIN_PRODUCER_SLEEP_US: u64 = 250;
/// Initial preallocated capacity for active-session latency samples.
const LATENCY_SAMPLE_CAPACITY: usize = 4_096;
/// Median percentile rank reported for active delivery latency.
const P50: usize = 50;
/// 99th percentile rank reported for active delivery latency.
const P99: usize = 99;
/// Consumer polling cadences compared: 60 Hz (`16 ms`) vs ProMotion 120 Hz (`8.33 ms`).
const CONSUMER_CADENCES: [(&str, u64); 2] = [("60Hz (16.00ms)", 16_000), ("120Hz (8.33ms)", 8_333)];

/// Queued output chunk emitted by a producer thread with its emission timestamp.
struct TimedChunk {
    /// Monotonic timestamp recorded immediately before enqueueing into the per-session channel.
    produced_at: Instant,
    /// Complete ANSI-aligned payload bytes emitted by the producer.
    payload: Vec<u8>,
}

/// Per-producer send/drop counters returned on thread join.
struct ProducerStats {
    /// Zero-based session index owned by this producer thread.
    session_idx: usize,
    /// Chunks successfully accepted by the per-session bounded channel.
    sent_chunks: u64,
    /// Chunks dropped because the per-session bounded channel was full.
    dropped_chunks: u64,
}

/// Builds a reusable 64 KiB ANSI build-log chunk without slicing any escape sequence across the boundary.
fn build_chunk_template(session_idx: usize) -> Vec<u8> {
    let line = format!(
        "\x1b[38;2;122;184;255m[s{session_idx:02}]\x1b[0m compiling module_target_{session_idx:02} ok (elapsed 12ms)\r\n"
    );
    let line_bytes = line.as_bytes();
    let mut out = Vec::with_capacity(CHUNK_BYTES);
    while out.len() + line_bytes.len() <= CHUNK_BYTES {
        out.extend_from_slice(line_bytes);
    }
    let remaining = CHUNK_BYTES - out.len();
    if remaining >= 2 {
        out.resize(CHUNK_BYTES - 2, b' ');
        out.extend_from_slice(b"\r\n");
    } else if remaining == 1 {
        out.push(b'\n');
    }
    out
}

/// Drains up to `max_chunks` from one per-session receiver, coalescing consecutive payloads before VT ingestion.
fn drain_coalesced_channel(
    rx: &Receiver<TimedChunk>,
    max_chunks: usize,
    latencies_out: Option<&mut Vec<f64>>,
) -> (usize, Vec<u8>) {
    let mut drained = 0usize;
    let mut coalesced = Vec::new();
    let mut latencies = latencies_out;

    while drained < max_chunks {
        match rx.try_recv() {
            Ok(chunk) => {
                drained += 1;
                if let Some(samples) = latencies.as_deref_mut() {
                    // Clamp latency at zero if two threads observe identical ticks.
                    let latency_ms = Instant::now()
                        .saturating_duration_since(chunk.produced_at)
                        .as_secs_f64()
                        * MS_PER_SEC;
                    samples.push(latency_ms);
                }
                if coalesced.is_empty() {
                    coalesced = chunk.payload;
                } else {
                    coalesced.extend_from_slice(&chunk.payload);
                }
            }
            Err(_) => break,
        }
    }
    (drained, coalesced)
}

/// Runs one 10-producer multi-session scaling scenario at `tick_interval_us`.
fn run_cadence_scenario(label: &str, tick_interval_us: u64) -> Result<(), Box<dyn Error>> {
    let size = TerminalSize::new(
        DEFAULT_TERMINAL_COLS,
        DEFAULT_TERMINAL_ROWS,
        DEFAULT_CELL_WIDTH_PX,
        DEFAULT_CELL_HEIGHT_PX,
    )?;
    let mut terminals = Vec::with_capacity(SESSION_COUNT);
    for _ in 0..SESSION_COUNT {
        terminals.push(GhosttyTerminalBackend::new(size)?);
    }

    let mut receivers: Vec<Receiver<TimedChunk>> = Vec::with_capacity(SESSION_COUNT);
    let stop = Arc::new(AtomicBool::new(false));
    let start_barrier = Arc::new(Barrier::new(SESSION_COUNT + 1));
    let chunk_interval_ns =
        (CHUNK_BYTES as u128 * NS_PER_SEC_U128) / u128::from(PRODUCER_BYTES_PER_SEC);
    let chunk_interval_ns = u64::try_from(chunk_interval_ns)
        .map_err(|_| io::Error::other("chunk interval overflowed u64"))?;

    let mut handles = Vec::with_capacity(SESSION_COUNT);
    for session_idx in 0..SESSION_COUNT {
        let (thread_tx, rx) = mpsc::sync_channel::<TimedChunk>(CHANNEL_CAPACITY_PER_SESSION);
        receivers.push(rx);
        let thread_stop = Arc::clone(&stop);
        let thread_barrier = Arc::clone(&start_barrier);
        let template = build_chunk_template(session_idx);
        let qos = ThreadQosClass::for_active(session_idx == ACTIVE_SESSION_IDX);

        let spawn_res = thread::Builder::new()
            .name(format!("bench-pty-{session_idx}"))
            .spawn(move || {
                apply_thread_qos(qos);
                thread_barrier.wait();
                let start = Instant::now();
                let mut sent_chunks = 0u64;
                let mut dropped_chunks = 0u64;
                let mut emitted = 0u64;

                while !thread_stop.load(Ordering::Acquire) {
                    // Clamp deadline offset at u64::MAX so long runs never wrap.
                    let next_emit_ns = emitted.saturating_mul(chunk_interval_ns);
                    let target = start + Duration::from_nanos(next_emit_ns);
                    let now = Instant::now();
                    if target > now {
                        // Clamp non-monotonic clock skew at zero wait.
                        let wait = target.saturating_duration_since(now);
                        if wait >= Duration::from_micros(MIN_PRODUCER_SLEEP_US) {
                            thread::sleep(wait);
                        } else {
                            thread::yield_now();
                        }
                        continue;
                    }

                    let chunk = TimedChunk {
                        produced_at: Instant::now(),
                        payload: template.clone(),
                    };
                    match thread_tx.try_send(chunk) {
                        Ok(()) => {
                            // Saturate chunk counters rather than wrapping on long stress runs.
                            sent_chunks = sent_chunks.saturating_add(1);
                        }
                        Err(TrySendError::Full(_)) => {
                            // Saturate drop counters rather than wrapping on full-queue floods.
                            dropped_chunks = dropped_chunks.saturating_add(1);
                        }
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                    // Saturate emitted count alongside send/drop counters.
                    emitted = emitted.saturating_add(1);
                }

                ProducerStats {
                    session_idx,
                    sent_chunks,
                    dropped_chunks,
                }
            });
        match spawn_res {
            Ok(handle) => handles.push(handle),
            Err(err) => {
                // Signal stop so no partial producer set leaks on spawn failure.
                stop.store(true, Ordering::Release);
                return Err(Box::new(io::Error::other(format!(
                    "failed to spawn producer {session_idx}: {err}"
                ))));
            }
        }
    }

    let tick_interval = Duration::from_micros(tick_interval_us);
    let run_duration = Duration::from_millis(RUN_DURATION_MS);

    start_barrier.wait();
    let run_start = Instant::now();
    let deadline = run_start + run_duration;

    let mut active_latencies_ms: Vec<f64> = Vec::with_capacity(LATENCY_SAMPLE_CAPACITY);
    let mut processed_bytes = 0u64;
    let mut ticks = 0u64;
    let mut active_snapshots = 0u64;
    let mut bg_cursor = 0usize;
    let mut consumer_error: Option<Box<dyn Error>> = None;

    while Instant::now() < deadline {
        let tick_start = Instant::now();
        let mut active_dirty = false;

        if let Some(active_rx) = receivers.get(ACTIVE_SESSION_IDX) {
            let (_, coalesced) = drain_coalesced_channel(
                active_rx,
                MAX_ACTIVE_CHUNKS_PER_POLL,
                Some(&mut active_latencies_ms),
            );
            if !coalesced.is_empty() {
                if let Some(terminal) = terminals.get_mut(ACTIVE_SESSION_IDX) {
                    if let Err(err) = terminal.feed_bytes(&coalesced) {
                        consumer_error = Some(Box::new(err));
                    } else {
                        let _ = terminal.drain_events();
                    }
                }
                // Saturate byte totals to avoid wrapping under sustained floods.
                processed_bytes = processed_bytes.saturating_add(coalesced.len() as u64);
                active_dirty = true;
            }
        }

        if consumer_error.is_some() {
            break;
        }

        let bg_count = SESSION_COUNT.saturating_sub(1);
        if let Some(per_bg_raw) = MAX_BG_CHUNKS_PER_POLL.checked_div(bg_count) {
            let mut remaining = MAX_BG_CHUNKS_PER_POLL;
            let per_bg_budget = per_bg_raw.max(1);
            let start = bg_cursor % bg_count;
            bg_cursor = bg_cursor.wrapping_add(1);
            for offset in 0..bg_count {
                if remaining == 0 {
                    break;
                }
                let session_idx = 1 + ((start + offset) % bg_count);
                if let Some(rx) = receivers.get(session_idx) {
                    let (drained, coalesced) =
                        drain_coalesced_channel(rx, remaining.min(per_bg_budget), None);
                    remaining = remaining.saturating_sub(drained);
                    if !coalesced.is_empty() {
                        if let Some(terminal) = terminals.get_mut(session_idx) {
                            if let Err(err) = terminal.feed_bytes(&coalesced) {
                                consumer_error = Some(Box::new(err));
                                break;
                            }
                            let _ = terminal.drain_events();
                        }
                        processed_bytes = processed_bytes.saturating_add(coalesced.len() as u64);
                    }
                }
            }
        }

        if consumer_error.is_some() {
            break;
        }

        if active_dirty && let Some(active_term) = terminals.get_mut(ACTIVE_SESSION_IDX) {
            match active_term.snapshot_shared() {
                Ok(snap) => {
                    black_box(snap);
                    // Saturate snapshot count across long runs.
                    active_snapshots = active_snapshots.saturating_add(1);
                }
                Err(err) => {
                    consumer_error = Some(Box::new(err));
                    break;
                }
            }
        }

        // Saturate tick counter across long runs.
        ticks = ticks.saturating_add(1);
        let next_tick = tick_start + tick_interval;
        let now = Instant::now();
        if next_tick > now {
            // Clamp sleep duration at zero when the tick already overran its budget.
            thread::sleep(next_tick.saturating_duration_since(now));
        }
    }

    stop.store(true, Ordering::Release);
    let elapsed_secs = run_start.elapsed().as_secs_f64().max(f64::EPSILON);

    let mut active_dropped = 0u64;
    let mut bg_dropped = 0u64;
    let mut total_offered_chunks = 0u64;
    for handle in handles {
        let stats = handle
            .join()
            .map_err(|_| io::Error::other("producer thread terminated abnormally"))?;
        // Saturate aggregated chunk counts across all 10 producers.
        total_offered_chunks = total_offered_chunks
            .saturating_add(stats.sent_chunks)
            .saturating_add(stats.dropped_chunks);
        if stats.session_idx == ACTIVE_SESSION_IDX {
            active_dropped = active_dropped.saturating_add(stats.dropped_chunks);
        } else {
            bg_dropped = bg_dropped.saturating_add(stats.dropped_chunks);
        }
    }

    if let Some(err) = consumer_error {
        return Err(err);
    }

    let processed_mib_s = (processed_bytes as f64 / BYTES_PER_MIB) / elapsed_secs;
    let offered_mib_s =
        ((total_offered_chunks as f64 * CHUNK_BYTES as f64) / BYTES_PER_MIB) / elapsed_secs;

    let measured_latencies_ms = active_latencies_ms.get(WARMUP_ITERS..).unwrap_or_default();
    println!(
        "{:<16} {:>9.2} {:>9.2} {:>10.2} {:>10.2} {:>10} {:>10} {:>6}/{:<5}",
        label,
        percentile_f64(measured_latencies_ms, P50),
        percentile_f64(measured_latencies_ms, P99),
        processed_mib_s,
        offered_mib_s,
        active_dropped,
        bg_dropped,
        active_snapshots,
        ticks,
    );
    common::record(&latency_id(label), "ms", measured_latencies_ms)
}

/// Metric id for one cadence's active-session delivery latency, e.g. `multi_session_scaling/60hz/active_latency`.
fn latency_id(label: &str) -> String {
    let cadence = label.split(' ').next().unwrap_or(label).to_lowercase();
    format!("multi_session_scaling/{cadence}/active_latency")
}

/// Runs both 60 Hz and 120 Hz multi-session scaling scenarios.
fn run() -> Result<(), Box<dyn Error>> {
    common::init()?;
    let chunk_kib = CHUNK_BYTES / BYTES_PER_KIB_USIZE;
    println!(
        "=== multi_session_scaling ({SESSION_COUNT} producers @ 10 MB/s, chunk={chunk_kib}KiB, per_session_queue={CHANNEL_CAPACITY_PER_SESSION}, window={RUN_DURATION_MS}ms) ==="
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
        if !common::selected(&latency_id(label)) {
            continue;
        }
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
