//! Multi-session drain benchmark through the real Session backends (#373).
//!
//! Ten Sessions (1 active + 9 background) each loop a real Claude Code capture as fast as their PTY drains. Every
//! UI tick calls the backend's own `poll_events_prioritized` (the ~512 KiB per-poll cap from #356; for `tmux -C`
//! also the worker's overflow queue from #366), parses each Session's bytes into its ghostty-vt terminal and
//! snapshots the active one, at 60 Hz and 120 Hz. Backends: `LocalPtySessionBackend` and a real local `tmux -C`
//! server through `RemoteTmuxSessionBackend::new_local` on a private socket.

mod common;

use std::error::Error;
use std::hint::black_box;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::{
    BYTES_PER_KIB, BYTES_PER_MIB, DEFAULT_CELL_HEIGHT_PX, DEFAULT_CELL_WIDTH_PX,
    DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS, MS_PER_SEC, WARMUP_ITERS, percentile_f64,
};
use owo_mux_app::{GhosttyTerminalBackend, LocalPtySessionBackend, RemoteTmuxSessionBackend};
use owo_mux_core::{
    HostId, LocalHostConfig, SessionBackend, SessionId, SessionOutputEvent, SessionSpawnConfig,
    TerminalBackend, TerminalSize,
};

/// Concurrent Sessions; `SessionId` 1 is the active one.
const SESSION_COUNT: u64 = 10;
/// The active Session the backends drain first.
const ACTIVE: SessionId = SessionId::new(1);
/// Measured window per (backend, cadence); long enough for `common::MIN_SAMPLES` ticks at 60 Hz.
const RUN_DURATION: Duration = Duration::from_millis(2_500);
/// Time allowed for the Sessions to start producing before the first window opens.
const WARMUP: Duration = Duration::from_millis(500);
/// UI tick cadences compared: 60 Hz and ProMotion 120 Hz.
const CADENCES: [(&str, Duration); 2] = [
    ("60Hz", Duration::from_micros(16_667)),
    ("120Hz", Duration::from_micros(8_333)),
];
/// Upper bound on one poll's output: the 512 KiB budget (`MAX_OUTPUT_BYTES_PER_POLL` in local_pty.rs,
/// `MAX_REMOTE_OUTPUT_BYTES_PER_POLL` in remote_tmux.rs) plus one 64 KiB chunk of overshoot for the active drain
/// and one for the background floor.
const POLL_BYTES_CEILING: usize = 512 * 1024 + 2 * 64 * 1024;
/// Host id the Sessions spawn on.
const HOST: &str = "local";

/// Kills the bench's private `tmux` server and removes its socket however the run ends.
struct TmuxServerGuard(String);

impl Drop for TmuxServerGuard {
    fn drop(&mut self) {
        let socket_path = Command::new("tmux")
            .args(["-L", &self.0, "display-message", "-p", "#{socket_path}"])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
        let killed = Command::new("tmux")
            .args(["-L", &self.0, "kill-server"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(err) = killed {
            eprintln!(
                "multi_session_scaling: tmux -L {} kill-server: {err}",
                self.0
            );
        }
        // tmux leaves the socket file behind after kill-server.
        match socket_path {
            Ok(path) if !path.is_empty() => {
                if let Err(err) = std::fs::remove_file(&path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("multi_session_scaling: remove {path}: {err}");
                }
            }
            Ok(_) => {}
            Err(err) => eprintln!("multi_session_scaling: tmux socket_path: {err}"),
        }
    }
}

/// Builds Session `session`'s spawn config running the `flood` shell loop.
fn spawn_config(session: u64, flood: &str) -> Result<SessionSpawnConfig, Box<dyn Error>> {
    Ok(SessionSpawnConfig {
        session_id: SessionId::new(session),
        host_id: HostId::new(HOST),
        title: Some(format!("flood-{session}")),
        program: Some("/bin/sh".into()),
        args: vec!["-c".into(), flood.into()],
        working_directory: Some("/tmp".into()),
        initial_size: TerminalSize::new(
            DEFAULT_TERMINAL_COLS,
            DEFAULT_TERMINAL_ROWS,
            DEFAULT_CELL_WIDTH_PX,
            DEFAULT_CELL_HEIGHT_PX,
        )?,
        extra_env: Default::default(),
    })
}

/// Spawns every Session, retrying while a `tmux` backend is still syncing its server.
fn spawn_all(backend: &mut dyn SessionBackend, flood: &str) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    for session in 1..=SESSION_COUNT {
        loop {
            match backend.spawn_session(spawn_config(session, flood)?) {
                Ok(()) => break,
                // Retried until the deadline; the last error is the one returned.
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                Err(err) => return Err(Box::new(err)),
            }
        }
    }
    Ok(())
}

/// Runs one measured window: poll → parse every Session → snapshot the active one, once per `tick`.
fn measure(
    label: &str,
    backend: &mut dyn SessionBackend,
    cadence: &str,
    tick: Duration,
) -> Result<(), Box<dyn Error>> {
    let size = TerminalSize::new(
        DEFAULT_TERMINAL_COLS,
        DEFAULT_TERMINAL_ROWS,
        DEFAULT_CELL_WIDTH_PX,
        DEFAULT_CELL_HEIGHT_PX,
    )?;
    let mut terminals = (0..SESSION_COUNT)
        .map(|_| GhosttyTerminalBackend::new(size))
        .collect::<Result<Vec<_>, _>>()?;
    let mut tick_ms = Vec::new();
    let mut max_poll_bytes = 0usize;
    let mut total_bytes = 0usize;
    let mut active_bytes = 0usize;
    let started = Instant::now();
    while started.elapsed() < RUN_DURATION {
        let tick_start = Instant::now();
        let mut poll_bytes = 0usize;
        let mut active_dirty = false;
        for event in backend.poll_events_prioritized(Some(ACTIVE)) {
            if let SessionOutputEvent::Output { session_id, bytes } = event {
                let idx = usize::try_from(session_id.raw().saturating_sub(1))?;
                let terminal = terminals
                    .get_mut(idx)
                    .ok_or("output for a Session the bench did not spawn")?;
                terminal.feed_bytes(&bytes)?;
                black_box(terminal.drain_events());
                poll_bytes += bytes.len();
                if session_id == ACTIVE {
                    active_bytes += bytes.len();
                    active_dirty = true;
                }
            }
        }
        if active_dirty && let Some(active) = terminals.first_mut() {
            black_box(active.snapshot_shared()?);
        }
        tick_ms.push(tick_start.elapsed().as_secs_f64() * MS_PER_SEC);
        max_poll_bytes = max_poll_bytes.max(poll_bytes);
        total_bytes += poll_bytes;
        thread::sleep(tick.saturating_sub(tick_start.elapsed()));
    }
    if max_poll_bytes > POLL_BYTES_CEILING {
        return Err(
            format!("{label}: one poll drained {max_poll_bytes} bytes, over the cap").into(),
        );
    }
    let secs = started.elapsed().as_secs_f64().max(f64::EPSILON);
    let tick_ms = tick_ms.get(WARMUP_ITERS..).unwrap_or_default();
    println!(
        "{label:<10} {cadence:<6} {:>6} {:>8.2} {:>8.2} {:>8.2} {:>8.2} {:>10.0} {:>9.1} {:>7.1}",
        tick_ms.len(),
        percentile_f64(tick_ms, 50),
        percentile_f64(tick_ms, 95),
        percentile_f64(tick_ms, 99),
        percentile_f64(tick_ms, 100),
        max_poll_bytes as f64 / BYTES_PER_KIB,
        total_bytes as f64 / BYTES_PER_MIB / secs,
        100.0 * active_bytes as f64 / total_bytes.max(1) as f64,
    );
    common::record(&tick_id(label, cadence), "ms", tick_ms)
}

/// Metric id for one backend and cadence's UI tick cost, e.g. `multi_session_scaling/local_pty/120hz/tick`.
fn tick_id(label: &str, cadence: &str) -> String {
    format!(
        "multi_session_scaling/{label}/{}/tick",
        cadence.to_lowercase()
    )
}

/// Whether any cadence of backend `label` passes `OWO_BENCH_FILTER`.
fn backend_selected(label: &str) -> bool {
    CADENCES
        .iter()
        .any(|&(cadence, _)| common::selected(&tick_id(label, cadence)))
}

/// Spawns the Sessions on `backend`, measures every cadence, then closes them.
fn bench_backend(
    label: &str,
    backend: &mut dyn SessionBackend,
    flood: &str,
) -> Result<(), Box<dyn Error>> {
    spawn_all(backend, flood)?;
    thread::sleep(WARMUP);
    for &(cadence, tick) in &CADENCES {
        if common::selected(&tick_id(label, cadence)) {
            measure(label, backend, cadence, tick)?;
        }
    }
    for session in 1..=SESSION_COUNT {
        backend.close_session(SessionId::new(session))?;
    }
    Ok(())
}

/// Runs the local PTY backend, then a private local `tmux -C` server.
fn run() -> Result<(), Box<dyn Error>> {
    let capture = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/fixtures/claude_reply.vt");
    // One `cat` streams the capture 512 times (~5 MiB) per fork, like the 34 MB `cat` burst in #367.
    let quoted = format!("'{}' ", capture.display());
    let flood = format!("while :; do cat {}; done", quoted.repeat(512));
    common::init()?;

    println!(
        "=== multi_session_scaling ({SESSION_COUNT} Sessions looping claude_reply.vt, window={}ms) ===",
        RUN_DURATION.as_millis()
    );
    println!(
        "{:<10} {:<6} {:>6} {:>8} {:>8} {:>8} {:>8} {:>10} {:>9} {:>7}",
        "backend",
        "tick",
        "ticks",
        "p50_ms",
        "p95_ms",
        "p99_ms",
        "max_ms",
        "maxpollKB",
        "MiB/s",
        "act%"
    );

    if backend_selected("local_pty") {
        bench_backend("local_pty", &mut LocalPtySessionBackend::new(), &flood)?;
    }
    if !backend_selected("local_tmux") {
        return Ok(());
    }

    let socket = format!("owo-mux-bench-{}", std::process::id());
    let _guard = TmuxServerGuard(socket.clone());
    let mut local = LocalHostConfig::new(HostId::new(HOST), "Local")?;
    local.tmux_socket = socket;
    bench_backend(
        "local_tmux",
        &mut RemoteTmuxSessionBackend::new_local(&local)?,
        &flood,
    )?;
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
