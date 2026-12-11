//! Deterministic, zero-side-effect simulation fixture for headless GUI and visual verification (`PROG-045`).
//!
//! Compiled strictly under `#[cfg(any(test, feature = "sim-harness"))]` so 100% of showcase
//! fixture data and temporary artifact helpers stay out of the shipped `owo-mux` binary.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AgentUsageMetrics, AmbientPreset, AppSettings, BuddySpecies, CockpitRuntime, CoreError,
    CpuMetrics, DEFAULT_LOCAL_HOST_ID, DEFAULT_LOCAL_HOST_LABEL, Host, HostId, MemoryMetrics,
    PowerEnvironment, PowerSource, ProcessMemoryEntry, RepoSlug, RightDrawerTab, SessionFolder,
    SessionHistoryEntry, SessionId, SessionStatus, SessionTelemetry, SidebarMode, StorageVolume,
    SystemMetricsSnapshot, TerminalSize, ThemePreset, TicketId, TicketRecord, TicketState,
    UsageCacheState,
};

use crate::app_adapters::{AppSessionBackend, AppTerminalBackend};
use crate::remote_tmux::RemoteConnectionStatus;

/// Deterministic animation phase clock (milliseconds) locking the Ambient bar for pixel-stable renders (`PROG-051`).
pub const DEFAULT_SIM_AMBIENT_PHASE_MS: u64 = 2_400;
/// Fixed Unix epoch timestamp in seconds powering deterministic usage freshness and history ages (`PROG-051`).
pub const DEFAULT_SIM_EPOCH_SECS: i64 = 1_760_000_000;
/// Fixed monotonic shell millisecond timestamp used when seeding simulated runtime events (`PROG-051`).
pub const DEFAULT_SIM_NOW_MS: u64 = 12_000;
/// Generic showcase GitHub repository owner (`MUX-02`, `PROG-051`).
pub const SIM_TICKET_REPO_OWNER: &str = "acme";
/// Generic showcase GitHub repository name (`MUX-02`, `PROG-051`).
pub const SIM_TICKET_REPO_NAME: &str = "alpha";
/// Bytes per GiB used for readable deterministic memory and storage capacity fixtures (`PROG-051`).
const GIB_BYTES: u64 = 1_024 * 1_024 * 1_024;
/// Bytes per MiB used for readable deterministic process RSS fixtures (`PROG-051`).
const MIB_BYTES: u64 = 1_024 * 1_024;
/// Milliseconds per minute used for deterministic closed-session history offsets (`PROG-051`).
const MS_PER_MINUTE: u64 = 60_000;
/// Process-wide monotonic sequence isolating concurrent `SimTempArtifactDir` folders.
static NEXT_SIM_TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Self-contained 1440px full-desktop HTML content written for the simulated Architecture Overview artifact (`MUX-02`).
const SAMPLE_ARCHITECTURE_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Architecture Overview</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    width: 1440px;
    min-height: 900px;
    padding: 36px 44px;
    background: #0d1117;
    color: #e6edf3;
    font: 16px/1.45 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  }
  .hero {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 28px 34px;
    border-radius: 16px;
    background: linear-gradient(125deg, #1b2a4a 0%, #1d3557 48%, #2a1f4d 100%);
    border: 2px solid #3b82f6;
    margin-bottom: 28px;
  }
  .hero h1 { font-size: 32px; font-weight: 700; color: #ffffff; letter-spacing: -0.02em; }
  .hero p { margin-top: 8px; font-size: 16px; color: #bfdbfe; }
  .hero-badges { display: flex; gap: 12px; }
  .badge {
    padding: 8px 16px;
    border-radius: 10px;
    font-size: 14px;
    font-weight: 600;
    background: #0f172a;
    border: 1px solid #60a5fa;
    color: #93c5fd;
  }
  .badge.ok { border-color: #34d399; color: #6ee7b7; }
  .metrics {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 20px;
    margin-bottom: 28px;
  }
  .metric {
    padding: 22px 24px;
    border-radius: 14px;
    background: #161b26;
    border: 1px solid #2b3446;
    border-top: 5px solid #3b82f6;
  }
  .metric.emerald { border-top-color: #10b981; }
  .metric.amber { border-top-color: #f59e0b; }
  .metric.violet { border-top-color: #a855f7; }
  .metric-label { font-size: 13px; text-transform: uppercase; letter-spacing: 0.08em; color: #94a3b8; }
  .metric-value { margin-top: 10px; font-size: 34px; font-weight: 700; color: #f8fafc; }
  .metric-sub { margin-top: 6px; font-size: 14px; color: #64748b; }
  .canvas-card {
    padding: 28px 32px;
    border-radius: 16px;
    background-color: #f8fafc;
    background-image: radial-gradient(#cbd5e1 1.5px, transparent 1.5px);
    background-size: 22px 22px;
    border: 2px solid #cbd5e1;
    color: #0f172a;
  }
  .canvas-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 22px;
  }
  .canvas-header h2 { font-size: 20px; font-weight: 700; color: #1e293b; }
  .canvas-header span { font-size: 14px; font-weight: 600; color: #475569; }
  .diagram-row {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 28px;
    align-items: stretch;
  }
  .node {
    padding: 22px;
    border-radius: 14px;
    border: 2px solid;
    box-shadow: 0 8px 20px rgba(15, 23, 42, 0.08);
  }
  .node h3 { font-size: 18px; font-weight: 700; margin-bottom: 8px; }
  .node p { font-size: 14px; line-height: 1.45; }
  .node.sky { background: #e0f2fe; border-color: #0284c7; color: #0c4a6e; }
  .node.mint { background: #dcfce7; border-color: #16a34a; color: #14532d; }
  .node.gold { background: #fef3c7; border-color: #d97706; color: #78350f; }
  .node.rose { background: #ffe4e6; border-color: #e11d48; color: #881337; }
</style>
</head>
<body>
  <section class="hero">
    <div>
      <h1>Alpha Ecosystem — System Architecture</h1>
      <p>Deterministic multi-host pipeline, compile-time adapter seams, and Metal frame verification</p>
    </div>
    <div class="hero-badges">
      <span class="badge ok">All Checks Passing</span>
      <span class="badge">1440×900 Desktop</span>
    </div>
  </section>
  <section class="metrics">
    <div class="metric">
      <div class="metric-label">Throughput</div>
      <div class="metric-value">142k/s</div>
      <div class="metric-sub">VT events processed</div>
    </div>
    <div class="metric emerald">
      <div class="metric-label">Frame Budget</div>
      <div class="metric-value">1.12 ms</div>
      <div class="metric-sub">p50 Metal paint time</div>
    </div>
    <div class="metric amber">
      <div class="metric-label">Active Hosts</div>
      <div class="metric-value">4 Nodes</div>
      <div class="metric-sub">Local + 3 remote pools</div>
    </div>
    <div class="metric violet">
      <div class="metric-label">Cache Hit Rate</div>
      <div class="metric-value">99.4%</div>
      <div class="metric-sub">0 ms snapshot reuse</div>
    </div>
  </section>
  <section class="canvas-card">
    <div class="canvas-header">
      <h2>Runtime Module Topology</h2>
      <span>Clean-room hexagonal architecture</span>
    </div>
    <div class="diagram-row">
      <div class="node sky">
        <h3>1. Core State</h3>
        <p>Pure state machine, port traits, and deterministic simulation doubles.</p>
      </div>
      <div class="node mint">
        <h3>2. Transport Seam</h3>
        <p>Multiplexed local PTY and remote SSH control streams with backoff.</p>
      </div>
      <div class="node gold">
        <h3>3. Snapshot Engine</h3>
        <p>Offscreen 1440×900 WebKit capture into bounded BGRA8 GPU textures.</p>
      </div>
      <div class="node rose">
        <h3>4. Metal Shell</h3>
        <p>Zero-allocation GPUI compositor with 0 Hz idle power discipline.</p>
      </div>
    </div>
  </section>
</body>
</html>
"#;

/// Self-contained dark-theme HTML content written for the simulated Latency Report artifact.
const SAMPLE_LATENCY_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Latency Report</title>
<style>
  body { margin: 0; padding: 24px; background: #10131a; color: #e6edf3; font: 14px/1.5 -apple-system, sans-serif; }
  h1 { margin: 0 0 12px; font-size: 18px; color: #93c5fd; }
  table { width: 100%; border-collapse: collapse; background: #161b26; }
  th, td { padding: 8px 10px; border: 1px solid #2b3240; text-align: left; }
</style>
</head>
<body>
  <h1>Frame &amp; VT Pipeline Latency</h1>
  <table>
    <tr><th>Stage</th><th>p50</th><th>p99</th></tr>
    <tr><td>VT Feed</td><td>0.18 ms</td><td>0.44 ms</td></tr>
    <tr><td>Frame Paint</td><td>1.12 ms</td><td>2.35 ms</td></tr>
  </table>
</body>
</html>
"#;

/// RAII temporary directory holding deterministic sample HTML artifacts, removed automatically on drop (`RULE-044`).
#[derive(Debug)]
pub struct SimTempArtifactDir {
    /// Absolute path of the temporary directory removed when the last `Arc` drops.
    root: PathBuf,
}

impl SimTempArtifactDir {
    /// Creates a unique temporary directory under `parent_dir` and writes the showcase HTML files.
    pub fn create_in(parent_dir: &Path) -> Result<(Self, Vec<(String, PathBuf)>), CoreError> {
        let seq = NEXT_SIM_TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = parent_dir.join(format!("owo-mux-sim-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).map_err(|err| {
            CoreError::backend(
                "sim fixture",
                format!(
                    "failed to create temp artifact dir {}: {err}",
                    root.display()
                ),
            )
        })?;

        let arch_path = root.join("architecture-overview.html");
        fs::write(&arch_path, SAMPLE_ARCHITECTURE_HTML).map_err(|err| {
            CoreError::backend(
                "sim fixture",
                format!("failed to write {}: {err}", arch_path.display()),
            )
        })?;

        let latency_path = root.join("latency-report.html");
        fs::write(&latency_path, SAMPLE_LATENCY_HTML).map_err(|err| {
            CoreError::backend(
                "sim fixture",
                format!("failed to write {}: {err}", latency_path.display()),
            )
        })?;

        Ok((
            Self { root },
            vec![
                ("Architecture Overview".into(), arch_path),
                ("Latency Report".into(), latency_path),
            ],
        ))
    }

    /// Returns the root directory path containing the temporary sample HTML artifacts.
    pub fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for SimTempArtifactDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Seed descriptor for a simulated remote SSH Host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimRemoteHostSeed {
    /// Stable Host identifier (for example `"devbox"`).
    pub id: HostId,
    /// User-visible Host label displayed in Sidebar, Settings, and System Monitor.
    pub label: String,
    /// Synthetic SSH alias stored on `HostKind::RemoteSsh`.
    pub ssh_alias: String,
    /// Deterministic connection status reported by `AppSessionBackend::Sim`.
    pub connection_status: RemoteConnectionStatus,
}

/// Seed descriptor for a simulated Sidebar Session folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimFolderSeed {
    /// Stable folder identifier (for example `"folder-workspace"`).
    pub id: String,
    /// User-visible folder name rendered in the Sidebar header.
    pub name: String,
    /// Whether the folder starts collapsed (`false` for expanded showcase folders).
    pub collapsed: bool,
}

/// Seed descriptor for a simulated Session, its status, telemetry, terminal text, and artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimSessionSeed {
    /// User-visible Session title rendered in Sidebar and Terminal headers.
    pub title: String,
    /// Target Host identifier (`local` or a seeded remote Host).
    pub host_id: HostId,
    /// Working directory seeded on the Session and `SimSessionBackend`.
    pub working_directory: String,
    /// Optional parent Sidebar folder ID (`None` places the Session at root level).
    pub folder_id: Option<String>,
    /// Target lifecycle status driven through OSC 7501 during seeding.
    pub status: SessionStatus,
    /// Optional foreground command name driving `DetectedAgentKind` (`"claude"`, `"codex"`, `"gemini"`, `"zsh"`).
    pub foreground_command: Option<String>,
    /// Live context usage % and active subagent count emitted via OSC 7501.
    pub telemetry: SessionTelemetry,
    /// Optional canonical Ticket ID linked to this Session.
    pub linked_ticket_id: Option<TicketId>,
    /// Terminal viewport lines emitted before OSC 7501 status updates.
    pub terminal_output: String,
    /// Explicit `(title, local_html_path)` artifact blocks emitted into the session stream for discovery.
    pub artifact_blocks: Vec<(String, PathBuf)>,
    /// Marks the single initially focused active Session.
    pub is_active: bool,
}

/// Complete deterministic UI fixture consumed by `CockpitShell::new_simulated` (`PROG-045`).
#[derive(Debug, Clone)]
pub struct SimFixture {
    /// Display label for the local Host (`"Local"`).
    pub local_host_label: String,
    /// Seeded remote SSH Hosts (zero real SSH connections opened).
    pub remote_hosts: Vec<SimRemoteHostSeed>,
    /// Seeded Sidebar folders in display order.
    pub folders: Vec<SimFolderSeed>,
    /// Seeded Sessions in display order.
    pub sessions: Vec<SimSessionSeed>,
    /// Active GitHub repository slug seeded into `TicketsPanelState`.
    pub tickets_repo: RepoSlug,
    /// Seeded Ticket records populating Tickets Drawer, Kanban Board, Ticket Detail, and Runbook Popover.
    pub tickets: Vec<TicketRecord>,
    /// Seeded closed-session history entries populating Session Tracker (`Cmd+Shift+S`).
    pub session_history: Vec<SessionHistoryEntry>,
    /// Deterministic per-Host `SystemMetricsSnapshot` readings powering System Monitor and Bottom Status Bar.
    pub system_metrics: BTreeMap<HostId, SystemMetricsSnapshot>,
    /// Built-in Ambient preset rendered in the paused top Ambient bar.
    pub ambient_preset: AmbientPreset,
    /// Whether the top Ambient bar starts visible.
    pub ambient_visible: bool,
    /// Fixed deterministic Ambient animation clock in milliseconds (`DEFAULT_SIM_AMBIENT_PHASE_MS`).
    pub ambient_phase_ms: u64,
    /// Initial Left Sidebar mode (`Expanded` or `Condensed`).
    pub sidebar_mode: SidebarMode,
    /// Initial active right-drawer tab (`Some(Tickets)`, `Some(Artifact)`, or `None` for collapsed).
    pub right_drawer_tab: Option<RightDrawerTab>,
    /// Initial built-in `ThemePreset`.
    pub theme_preset: ThemePreset,
    /// Base `AppSettings` applied without reading or writing `settings.json`.
    pub app_settings: AppSettings,
    /// Initial Keep Alive toggle state backed by `SimPowerAssertion`.
    pub keep_alive_enabled: bool,
    /// Deterministic local power supply and external display environment.
    pub power_environment: PowerEnvironment,
    /// Fixed monotonic shell millisecond timestamp for seeding events.
    pub now_ms: u64,
    /// Fixed wall-clock Unix epoch timestamp in seconds for deterministic usage/history ages.
    pub epoch_secs: i64,
    /// Owned RAII handle retaining temporary local HTML artifact files until the fixture and shell drop.
    artifact_temp_dir: Option<Arc<SimTempArtifactDir>>,
    /// Ordered `(title, path)` pairs of the generated sample HTML artifact files.
    artifact_files: Vec<(String, PathBuf)>,
}

/// Output returned by `SimFixture::build_runtime` for both `CockpitShell::new_simulated` and unit tests.
pub(crate) struct BuiltSimRuntime {
    /// Seeded `CockpitRuntime` backed by `AppSessionBackend::Sim` and `AppTerminalBackend::Sim`.
    pub(crate) runtime: CockpitRuntime<AppSessionBackend, AppTerminalBackend>,
    /// Spawned `SessionId`s in fixture display order.
    pub(crate) session_ids: Vec<SessionId>,
}

impl SimFixture {
    /// Builds the canonical 100%-generic showcase fixture with sample HTML artifacts in `std::env::temp_dir()`.
    pub fn showcase() -> Result<Self, CoreError> {
        let temp_root = std::env::temp_dir();
        Self::showcase_in_dir(&temp_root)
    }

    /// Builds the canonical 100%-generic showcase fixture, placing its temporary HTML artifacts inside `temp_root`.
    pub fn showcase_in_dir(temp_root: &Path) -> Result<Self, CoreError> {
        let (temp_dir, artifact_files) = SimTempArtifactDir::create_in(temp_root)?;
        let temp_dir = Arc::new(temp_dir);

        let local_id = HostId::new(DEFAULT_LOCAL_HOST_ID);
        let remote_id = HostId::new("devbox");
        let tickets_repo =
            RepoSlug::parse(&format!("{SIM_TICKET_REPO_OWNER}/{SIM_TICKET_REPO_NAME}"))?;
        let ticket_101_id = TicketId::new(format!("{tickets_repo}#101"));
        let ticket_102_id = TicketId::new(format!("{tickets_repo}#102"));

        let folders = vec![SimFolderSeed {
            id: "folder-workspace".into(),
            name: "Workspace".into(),
            collapsed: false,
        }];

        let sessions = vec![
            SimSessionSeed {
                title: "Alpha Ecosystem".into(),
                host_id: local_id.clone(),
                working_directory: "/workspace/alpha-ecosystem".into(),
                folder_id: Some("folder-workspace".into()),
                status: SessionStatus::Running,
                foreground_command: Some("claude".into()),
                telemetry: SessionTelemetry {
                    context_used_percent: Some(42),
                    active_subagents: Some(3),
                    ..SessionTelemetry::default()
                },
                linked_ticket_id: Some(ticket_101_id.clone()),
                terminal_output: concat!(
                    "\x1b[1;36malpha-ecosystem\x1b[0m \x1b[90m(main)\x1b[0m $ claude\r\n",
                    "\x1b[32m●\x1b[0m Running verification suite across 3 parallel subagents...\r\n",
                    "  ├─ \x1b[34m[agent-1]\x1b[0m adapter_seam -> \x1b[32mPASS\x1b[0m (zero-cost dispatch => ok)\r\n",
                    "  ├─ \x1b[35m[agent-2]\x1b[0m sidebar_rail !== \x1b[33mWARN\x1b[0m (geometry clamped >= 60px)\r\n",
                    "  └─ \x1b[36m[agent-3]\x1b[0m metal_frame  -> \x1b[32mPASS\x1b[0m (\x1b[31m0\x1b[0m regressions, hash stable)\r\n",
                    "\x1b[90mContext 42% · 3 subagents active\x1b[0m\r\n",
                )
                .into(),
                artifact_blocks: artifact_files.clone(),
                is_active: true,
            },
            SimSessionSeed {
                title: "Billing API".into(),
                host_id: local_id.clone(),
                working_directory: "/workspace/billing-api".into(),
                folder_id: Some("folder-workspace".into()),
                status: SessionStatus::NeedsAttention,
                foreground_command: Some("codex".into()),
                telemetry: SessionTelemetry {
                    context_used_percent: Some(68),
                    active_subagents: None,
                    ..SessionTelemetry::default()
                },
                linked_ticket_id: None,
                terminal_output: concat!(
                    "\x1b[1;33mbilling-api\x1b[0m $ codex\r\n",
                    "\x1b[33m?\x1b[0m Approve migration dry-run against staging fixture? [y/N]\r\n",
                )
                .into(),
                artifact_blocks: Vec::new(),
                is_active: false,
            },
            SimSessionSeed {
                title: "Docs Site".into(),
                host_id: local_id.clone(),
                working_directory: "/workspace/docs-site".into(),
                folder_id: Some("folder-workspace".into()),
                status: SessionStatus::Stopped,
                foreground_command: Some("zsh".into()),
                telemetry: SessionTelemetry {
                    context_used_percent: Some(15),
                    active_subagents: None,
                    ..SessionTelemetry::default()
                },
                linked_ticket_id: None,
                terminal_output: "\x1b[90mdocs-site (main) $\x1b[0m \r\n".into(),
                artifact_blocks: Vec::new(),
                is_active: false,
            },
            SimSessionSeed {
                title: "Migration Runner".into(),
                host_id: remote_id.clone(),
                working_directory: "/srv/workspace/migrations".into(),
                folder_id: Some("folder-workspace".into()),
                status: SessionStatus::Error,
                foreground_command: Some("claude".into()),
                telemetry: SessionTelemetry {
                    context_used_percent: Some(88),
                    active_subagents: None,
                    ..SessionTelemetry::default()
                },
                linked_ticket_id: None,
                terminal_output: concat!(
                    "\x1b[1;31merror[E0308]\x1b[0m: schema checksum mismatch on step 4\r\n",
                    "Process exited with status 1\r\n",
                )
                .into(),
                artifact_blocks: Vec::new(),
                is_active: false,
            },
            SimSessionSeed {
                title: "Release Pipeline".into(),
                host_id: remote_id.clone(),
                working_directory: "/srv/workspace/release".into(),
                folder_id: None,
                status: SessionStatus::Running,
                foreground_command: Some("gemini".into()),
                telemetry: SessionTelemetry {
                    context_used_percent: Some(31),
                    active_subagents: Some(1),
                    ..SessionTelemetry::default()
                },
                linked_ticket_id: Some(ticket_102_id.clone()),
                terminal_output: concat!(
                    "\x1b[1;35mrelease-pipeline\x1b[0m $ gemini\r\n",
                    "\x1b[32m●\x1b[0m Building signed release archive on devbox...\r\n",
                )
                .into(),
                artifact_blocks: Vec::new(),
                is_active: false,
            },
            SimSessionSeed {
                title: "Sandbox Shell".into(),
                host_id: local_id.clone(),
                working_directory: "/workspace/sandbox".into(),
                folder_id: None,
                status: SessionStatus::Stopped,
                foreground_command: Some("zsh".into()),
                telemetry: SessionTelemetry::default(),
                linked_ticket_id: None,
                terminal_output: "\x1b[90msandbox $\x1b[0m \r\n".into(),
                artifact_blocks: Vec::new(),
                is_active: false,
            },
        ];

        let tickets = build_showcase_tickets(&tickets_repo);
        let session_history = build_showcase_history(&local_id, &remote_id, &ticket_101_id);
        let system_metrics = build_showcase_metrics(&local_id, &remote_id);

        Ok(Self {
            local_host_label: DEFAULT_LOCAL_HOST_LABEL.into(),
            remote_hosts: vec![SimRemoteHostSeed {
                id: remote_id,
                label: "devbox".into(),
                ssh_alias: "devbox".into(),
                connection_status: RemoteConnectionStatus::Connected,
            }],
            folders,
            sessions,
            tickets_repo,
            tickets,
            session_history,
            system_metrics,
            ambient_preset: AmbientPreset::HarmonicRibbons,
            ambient_visible: true,
            ambient_phase_ms: DEFAULT_SIM_AMBIENT_PHASE_MS,
            sidebar_mode: SidebarMode::Expanded,
            right_drawer_tab: Some(RightDrawerTab::Tickets),
            theme_preset: ThemePreset::Midnight,
            app_settings: AppSettings::default(),
            keep_alive_enabled: true,
            power_environment: PowerEnvironment {
                source: PowerSource::Ac,
                external_display_connected: true,
            },
            now_ms: DEFAULT_SIM_NOW_MS,
            epoch_secs: DEFAULT_SIM_EPOCH_SECS,
            artifact_temp_dir: Some(temp_dir),
            artifact_files,
        })
    }

    /// Returns the shared RAII temp artifact directory handle, keeping local sample HTML files alive while held.
    pub(crate) fn artifact_temp_dir(&self) -> Option<Arc<SimTempArtifactDir>> {
        self.artifact_temp_dir.clone()
    }

    /// Returns the `(title, path)` list of local sample HTML artifact files created by this fixture.
    pub fn artifact_files(&self) -> &[(String, PathBuf)] {
        &self.artifact_files
    }

    /// Materializes this fixture into a fully seeded `CockpitRuntime<AppSessionBackend, AppTerminalBackend>`.
    pub(crate) fn build_runtime(
        &self,
        initial_size: TerminalSize,
    ) -> Result<BuiltSimRuntime, CoreError> {
        let local_host = Host::local(
            HostId::new(DEFAULT_LOCAL_HOST_ID),
            self.local_host_label.clone(),
        );
        let remote_statuses: BTreeMap<HostId, RemoteConnectionStatus> = self
            .remote_hosts
            .iter()
            .map(|remote| (remote.id.clone(), remote.connection_status.clone()))
            .collect();
        let mut runtime = CockpitRuntime::new(
            local_host,
            AppSessionBackend::sim(remote_statuses),
            initial_size,
            AppTerminalBackend::new_sim,
        );

        for remote in &self.remote_hosts {
            runtime.register_host(Host::remote_ssh(
                remote.id.clone(),
                remote.label.clone(),
                remote.ssh_alias.clone(),
            ))?;
        }

        let domain_folders: Vec<SessionFolder> = self
            .folders
            .iter()
            .map(|folder| SessionFolder {
                id: folder.id.clone(),
                name: folder.name.clone(),
                collapsed: folder.collapsed,
            })
            .collect();
        runtime.restore_folders(domain_folders);

        let domain_tickets = self
            .tickets
            .iter()
            .map(|record| {
                let state = if record.is_open {
                    TicketState::Frontier
                } else {
                    TicketState::Closed
                };
                record.to_domain_ticket(state, None)
            })
            .collect();
        runtime.sync_tickets(domain_tickets);

        let mut session_ids = Vec::with_capacity(self.sessions.len());
        let mut active_session_id = None;

        for seed in &self.sessions {
            let session_id = runtime.spawn_session(
                &seed.host_id,
                seed.title.clone(),
                None,
                Vec::new(),
                Some(seed.working_directory.clone()),
            )?;
            if let Some(folder_id) = seed.folder_id.as_deref() {
                runtime.set_session_folder(session_id, Some(folder_id))?;
            }
            if let Some(sim_backend) = runtime.session_backend_mut().as_sim_mut() {
                sim_backend
                    .set_working_directory(session_id, Some(seed.working_directory.clone()))?;
                sim_backend.set_foreground_command(session_id, seed.foreground_command.clone())?;
            }
            if seed.is_active {
                active_session_id = Some(session_id);
            }
            session_ids.push(session_id);
        }

        let active_session_id = active_session_id.or_else(|| session_ids.first().copied());
        runtime.set_window_focused(true)?;

        // Seed Stopped/idle sessions while focused so OSC 7501 `state=idle` transitions cleanly to `Stopped` without triggering unread completion attention.
        let mut tick_ms = self.now_ms.saturating_sub(2_000);
        for (seed, &session_id) in self.sessions.iter().zip(session_ids.iter()) {
            if seed.status != SessionStatus::Stopped {
                continue;
            }
            runtime.focus_session(session_id)?;
            enqueue_session_seed_output(&mut runtime, session_id, seed)?;
            tick_ms = tick_ms.saturating_add(100);
            let _ = runtime.pump_events_detailed_at(tick_ms)?;
        }

        if let Some(active_id) = active_session_id {
            runtime.focus_session(active_id)?;
        }

        for (seed, &session_id) in self.sessions.iter().zip(session_ids.iter()) {
            if seed.status == SessionStatus::Stopped {
                continue;
            }
            enqueue_session_seed_output(&mut runtime, session_id, seed)?;
        }
        let _ = runtime.pump_events_detailed_at(self.now_ms)?;

        for (seed, &session_id) in self.sessions.iter().zip(session_ids.iter()) {
            if let Some(ticket_id) = seed.linked_ticket_id.as_ref() {
                runtime.link_session_to_ticket(session_id, ticket_id.clone(), None)?;
            }
        }

        if let Some(active_id) = active_session_id {
            runtime.focus_session(active_id)?;
        }

        Ok(BuiltSimRuntime {
            runtime,
            session_ids,
        })
    }
}

/// Formats and enqueues a Session seed's terminal output, explicit artifact blocks, and OSC 7501 status/telemetry payload.
fn enqueue_session_seed_output(
    runtime: &mut CockpitRuntime<AppSessionBackend, AppTerminalBackend>,
    session_id: SessionId,
    seed: &SimSessionSeed,
) -> Result<(), CoreError> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(seed.terminal_output.as_bytes());
    for (title, path) in &seed.artifact_blocks {
        let block = format!("📄 Artifact - {title}\r\n{}\r\n", path.display());
        bytes.extend_from_slice(block.as_bytes());
    }
    let osc_payload = format_osc_7501_seed(seed.status, &seed.telemetry);
    bytes.extend_from_slice(osc_payload.as_bytes());

    let sim_backend = runtime
        .session_backend_mut()
        .as_sim_mut()
        .ok_or_else(|| CoreError::backend("sim fixture", "expected simulated session backend"))?;
    sim_backend.push_output(session_id, bytes)
}

/// Encodes a deterministic OSC 7501 status and telemetry escape sequence for `status` and `telemetry`.
fn format_osc_7501_seed(status: SessionStatus, telemetry: &SessionTelemetry) -> String {
    let state_token = match status {
        SessionStatus::Running => "state=working",
        SessionStatus::NeedsAttention => "state=blocked:kind=permission",
        SessionStatus::Stopped => "state=idle",
        SessionStatus::Error => "state=error",
    };
    let mut parts = vec![state_token.to_string()];
    if let Some(ctx) = telemetry.context_used_percent {
        parts.push(format!("ctx={ctx}"));
    }
    if let Some(subagents) = telemetry.active_subagents {
        parts.push(format!("subagents={subagents}"));
    }
    format!("\x1b]7501;{}\x1b\\", parts.join(":"))
}

/// Builds 4 realistic, 100%-generic showcase Tickets spanning runbook steps, deploy tags, and triage states.
fn build_showcase_tickets(repo: &RepoSlug) -> Vec<TicketRecord> {
    let rollout_step_8 = concat!(
        "## Plan\n\n",
        "- **Tier:** Standard\n",
        "- **Summary:** Add build-time simulation seam and deterministic showcase fixture.\n\n",
        "## Rollout\n",
        "- [x] 1. Research and plan\n",
        "- [x] 2. Workspace\n",
        "- [x] 3. Implement\n",
        "- [x] 4. Reviews\n",
        "- [x] 5. Cleanup\n",
        "- [x] 6. Test\n",
        "- [x] 7. PR\n",
        "- [ ] 8. Sign-off and merge\n",
        "- [ ] 9. Deploy\n",
        "- [ ] 10. Monitor\n",
        "- [ ] 11. Teardown\n",
        "- [ ] 12. Comment cleanup\n",
        "- [ ] 13. Human review\n",
    );
    let rollout_step_3 = concat!(
        "## Plan\n\n",
        "Verify triple-buffered NV12 ambient surface rendering on Apple Silicon.\n\n",
        "## Rollout\n",
        "- [x] 1. Research and plan\n",
        "- [x] 2. Workspace\n",
        "- [ ] 3. Implement\n",
        "- [ ] 4. Reviews\n",
        "- [ ] 5. Cleanup\n",
        "- [ ] 6. Test\n",
        "- [ ] 7. PR\n",
        "- [ ] 8. Sign-off and merge\n",
        "- [-] 9. Deploy (n/a: local app)\n",
        "- [-] 10. Monitor (n/a: local app)\n",
        "- [ ] 11. Teardown\n",
        "- [ ] 12. Comment cleanup\n",
        "- [ ] 13. Human review\n",
    );
    let rollout_step_13 = concat!(
        "## Summary\n\n",
        "Verify exponential reconnect jitter bounds for remote SSH hosts.\n\n",
        "## Rollout\n",
        "- [x] 1. Research and plan\n",
        "- [x] 2. Workspace\n",
        "- [x] 3. Implement\n",
        "- [x] 4. Reviews\n",
        "- [x] 5. Cleanup\n",
        "- [x] 6. Test\n",
        "- [x] 7. PR\n",
        "- [x] 8. Sign-off and merge\n",
        "- [-] 9. Deploy (n/a: local app)\n",
        "- [-] 10. Monitor (n/a: local app)\n",
        "- [x] 11. Teardown\n",
        "- [x] 12. Comment cleanup\n",
        "- [ ] 13. Human review\n",
    );

    vec![
        TicketRecord {
            id: TicketId::new(format!("{repo}#101")),
            repository: repo.clone(),
            number: 101,
            title: "Ship deterministic simulation harness".into(),
            url: format!("https://github.com/{repo}/issues/101"),
            body: rollout_step_8.into(),
            labels: vec![
                "ready-for-agent".into(),
                "runbook:08-sign-off".into(),
                "deploy".into(),
            ],
            assignees: vec!["alex".into()],
            is_open: true,
            parent_number: None,
            sub_issue_total: 4,
            sub_issue_completed: 3,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: Some("2026-10-10T18:30:00Z".into()),
            author: Some("alex".into()),
            comment_count: 6,
        },
        TicketRecord {
            id: TicketId::new(format!("{repo}#102")),
            repository: repo.clone(),
            number: 102,
            title: "Verify zero-copy ambient surface frames".into(),
            url: format!("https://github.com/{repo}/issues/102"),
            body: rollout_step_3.into(),
            labels: vec!["ready-for-agent".into(), "runbook:03-implement".into()],
            assignees: vec!["sam".into()],
            is_open: true,
            parent_number: None,
            sub_issue_total: 2,
            sub_issue_completed: 1,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: Some("2026-10-10T17:15:00Z".into()),
            author: Some("sam".into()),
            comment_count: 2,
        },
        TicketRecord {
            id: TicketId::new(format!("{repo}#103")),
            repository: repo.clone(),
            number: 103,
            title: "Review multi-host reconnect backoff".into(),
            url: format!("https://github.com/{repo}/issues/103"),
            body: rollout_step_13.into(),
            labels: vec!["ready-for-human".into(), "runbook:13-human-review".into()],
            assignees: vec!["jordan".into()],
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 1,
            blocked_by_numbers: vec![101],
            updated_at: Some("2026-10-10T15:40:00Z".into()),
            author: Some("jordan".into()),
            comment_count: 4,
        },
        TicketRecord {
            id: TicketId::new(format!("{repo}#104")),
            repository: repo.clone(),
            number: 104,
            title: "Audit sidebar condensed badge contrast".into(),
            url: format!("https://github.com/{repo}/issues/104"),
            body: "Check badge contrast ratios across Midnight, Dusk, and Nord presets.".into(),
            labels: vec!["needs-triage".into()],
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: Some("2026-10-10T12:00:00Z".into()),
            author: Some("morgan".into()),
            comment_count: 1,
        },
    ]
}

/// Builds 3 generic recently closed Session history entries for deterministic Session Tracker rendering.
fn build_showcase_history(
    local_id: &HostId,
    remote_id: &HostId,
    linked_ticket_id: &TicketId,
) -> Vec<SessionHistoryEntry> {
    let base_epoch_ms = u64::try_from(DEFAULT_SIM_EPOCH_SECS)
        .unwrap_or(0)
        .saturating_mul(1_000);
    vec![
        SessionHistoryEntry {
            session_id: Some("s-101".into()),
            title: "Auth Service Refactor".into(),
            host_id: local_id.clone(),
            working_directory: Some("/workspace/auth-service".into()),
            tmux_pane_id: None,
            buddy_species: Some(BuddySpecies::Neko),
            buddy_icon: None,
            linked_ticket_id: Some(linked_ticket_id.clone()),
            agent_session_id: Some("11111111-2222-4333-8444-555555555555".into()),
            closed_at_ms: base_epoch_ms.saturating_sub(12 * MS_PER_MINUTE),
        },
        SessionHistoryEntry {
            session_id: Some("s-102".into()),
            title: "CI Matrix Tuning".into(),
            host_id: remote_id.clone(),
            working_directory: Some("/srv/workspace/ci-matrix".into()),
            tmux_pane_id: Some("%14".into()),
            buddy_species: Some(BuddySpecies::Pincer),
            buddy_icon: None,
            linked_ticket_id: None,
            agent_session_id: None,
            closed_at_ms: base_epoch_ms.saturating_sub(45 * MS_PER_MINUTE),
        },
        SessionHistoryEntry {
            session_id: Some("s-103".into()),
            title: "Storage Benchmarks".into(),
            host_id: local_id.clone(),
            working_directory: Some("/workspace/storage-bench".into()),
            tmux_pane_id: None,
            buddy_species: Some(BuddySpecies::Spark),
            buddy_icon: None,
            linked_ticket_id: None,
            agent_session_id: None,
            closed_at_ms: base_epoch_ms.saturating_sub(180 * MS_PER_MINUTE),
        },
    ]
}

/// Builds deterministic `SystemMetricsSnapshot` entries for both `local` and `devbox` Hosts.
fn build_showcase_metrics(
    local_id: &HostId,
    remote_id: &HostId,
) -> BTreeMap<HostId, SystemMetricsSnapshot> {
    let local_usage = AgentUsageMetrics {
        epoch_secs: DEFAULT_SIM_EPOCH_SECS.saturating_sub(30),
        five_hour_percent: 38.0,
        five_hour_reset: "2h14m".into(),
        seven_day_percent: 54.0,
        seven_day_reset: "4d11h".into(),
        pace_percent: 6,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    };
    let remote_usage = AgentUsageMetrics {
        epoch_secs: DEFAULT_SIM_EPOCH_SECS.saturating_sub(45),
        five_hour_percent: 62.0,
        five_hour_reset: "1h08m".into(),
        seven_day_percent: 71.0,
        seven_day_reset: "3d04h".into(),
        pace_percent: -7,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    };

    let mut map = BTreeMap::new();
    map.insert(
        local_id.clone(),
        SystemMetricsSnapshot {
            host_id: local_id.clone(),
            collected_at_epoch_secs: DEFAULT_SIM_EPOCH_SECS,
            cpu: CpuMetrics {
                global_percent: 34.2,
                per_core_percent: vec![42.0, 38.5, 31.0, 29.5, 36.0, 33.5, 31.5, 31.6],
            },
            memory: MemoryMetrics {
                ram_used_bytes: 14 * GIB_BYTES,
                ram_total_bytes: 32 * GIB_BYTES,
                swap_used_bytes: 512 * MIB_BYTES,
                swap_total_bytes: 4 * GIB_BYTES,
            },
            top_processes: vec![
                ProcessMemoryEntry {
                    name: "rustc".into(),
                    rss_bytes: 2_140 * MIB_BYTES,
                },
                ProcessMemoryEntry {
                    name: "owo-mux".into(),
                    rss_bytes: 312 * MIB_BYTES,
                },
                ProcessMemoryEntry {
                    name: "cargo".into(),
                    rss_bytes: 245 * MIB_BYTES,
                },
                ProcessMemoryEntry {
                    name: "node".into(),
                    rss_bytes: 198 * MIB_BYTES,
                },
                ProcessMemoryEntry {
                    name: "git".into(),
                    rss_bytes: 64 * MIB_BYTES,
                },
            ],
            storage: vec![
                StorageVolume {
                    mount_point: "/".into(),
                    used_bytes: 128 * GIB_BYTES,
                    total_bytes: 256 * GIB_BYTES,
                },
                StorageVolume {
                    mount_point: "/Volumes/Workspace".into(),
                    used_bytes: 620 * GIB_BYTES,
                    total_bytes: 1_800 * GIB_BYTES,
                },
            ],
            agent_usage: UsageCacheState::Available(local_usage),
            raw_cpu_ticks: None,
        },
    );
    map.insert(
        remote_id.clone(),
        SystemMetricsSnapshot {
            host_id: remote_id.clone(),
            collected_at_epoch_secs: DEFAULT_SIM_EPOCH_SECS,
            cpu: CpuMetrics {
                global_percent: 61.8,
                per_core_percent: vec![
                    72.0, 68.0, 65.0, 59.0, 64.0, 60.0, 58.0, 56.0, 63.0, 61.0, 57.0, 59.0,
                ],
            },
            memory: MemoryMetrics {
                ram_used_bytes: 42 * GIB_BYTES,
                ram_total_bytes: 64 * GIB_BYTES,
                swap_used_bytes: GIB_BYTES,
                swap_total_bytes: 8 * GIB_BYTES,
            },
            top_processes: vec![
                ProcessMemoryEntry {
                    name: "rustc".into(),
                    rss_bytes: 4_800 * MIB_BYTES,
                },
                ProcessMemoryEntry {
                    name: "postgres".into(),
                    rss_bytes: 1_280 * MIB_BYTES,
                },
                ProcessMemoryEntry {
                    name: "tmux".into(),
                    rss_bytes: 96 * MIB_BYTES,
                },
                ProcessMemoryEntry {
                    name: "sshd".into(),
                    rss_bytes: 42 * MIB_BYTES,
                },
            ],
            storage: vec![
                StorageVolume {
                    mount_point: "/".into(),
                    used_bytes: 96 * GIB_BYTES,
                    total_bytes: 200 * GIB_BYTES,
                },
                StorageVolume {
                    mount_point: "/srv/data".into(),
                    used_bytes: 1_420 * GIB_BYTES,
                    total_bytes: 2_000 * GIB_BYTES,
                },
            ],
            agent_usage: UsageCacheState::Available(remote_usage),
            raw_cpu_ticks: None,
        },
    );
    map
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        AmbientSliverState, CoreError, DetectedAgentKind, HostId, SessionStatus, SessionTelemetry,
        StatusBarInput, StatusBarSettings, TerminalSize, TicketId, UsageCacheState,
        project_runbook_progress_popover, project_status_bar,
    };

    use super::{DEFAULT_SIM_AMBIENT_PHASE_MS, SimFixture};
    use crate::panels::AmbientSliverHost;
    use crate::remote_tmux::RemoteConnectionStatus;

    #[test]
    fn showcase_fixture_seeds_all_required_entities_and_cleans_up_temp_artifacts_on_drop()
    -> Result<(), CoreError> {
        let artifact_paths;
        {
            let fixture = SimFixture::showcase()?;
            assert_eq!(fixture.ambient_phase_ms, DEFAULT_SIM_AMBIENT_PHASE_MS);
            assert!(fixture.ambient_visible);
            assert_eq!(fixture.folders.len(), 1);
            assert_eq!(fixture.folders[0].name, "Workspace");
            assert!(!fixture.folders[0].collapsed);
            assert_eq!(fixture.sessions.len(), 6);
            assert_eq!(fixture.tickets.len(), 4);
            assert_eq!(fixture.session_history.len(), 3);
            assert_eq!(fixture.system_metrics.len(), 2);

            artifact_paths = fixture
                .artifact_files()
                .iter()
                .map(|(_, path)| path.clone())
                .collect::<Vec<_>>();
            assert_eq!(artifact_paths.len(), 2);
            for path in &artifact_paths {
                assert!(
                    path.is_file(),
                    "expected sample HTML artifact to exist at {}",
                    path.display()
                );
            }

            let runbook_ticket = fixture
                .tickets
                .iter()
                .find(|ticket| {
                    ticket.has_label("runbook:08-sign-off") && ticket.has_label("deploy")
                })
                .ok_or_else(|| {
                    CoreError::backend(
                        "test",
                        "expected showcase ticket with runbook:08-sign-off and deploy labels",
                    )
                })?;
            let popover = project_runbook_progress_popover(runbook_ticket).ok_or_else(|| {
                CoreError::backend("test", "expected parsed runbook popover checklist")
            })?;
            assert_eq!(popover.steps.len(), 13);
            assert_eq!(popover.completed_count, 7);

            let local_metrics = fixture
                .system_metrics
                .get(&HostId::new("local"))
                .ok_or_else(|| CoreError::backend("test", "missing local metrics"))?;
            assert!(matches!(
                local_metrics.agent_usage,
                UsageCacheState::Available(_)
            ));
            let local_status_bar = project_status_bar(&StatusBarInput {
                settings: StatusBarSettings::default(),
                telemetry: SessionTelemetry::default(),
                usage: &local_metrics.agent_usage,
                now_epoch_secs: fixture.epoch_secs,
                keep_alive_enabled: fixture.keep_alive_enabled,
                active_host_label: Some(&fixture.local_host_label),
                system_metrics: Some(local_metrics),
            })
            .ok_or_else(|| CoreError::backend("test", "expected showcase status bar view"))?;
            let local_pill = local_status_bar
                .system_pill
                .as_ref()
                .ok_or_else(|| CoreError::backend("test", "missing showcase system stats"))?;
            assert_eq!(local_pill.host_label.as_deref(), Some("Local"));
            assert_eq!(local_pill.label, "Local · CPU 34% · RAM 44% · Disk 50%");
            assert_eq!(
                local_pill.tooltip,
                "Local · Click to open System Monitor (⌘S) · Keep Alive On"
            );

            let size = TerminalSize::new(100, 32, 8, 16)?;
            let mut built = fixture.build_runtime(size)?;
            assert_eq!(built.session_ids.len(), 6);

            let controller = built.runtime.controller();
            assert_eq!(controller.hosts().len(), 2);
            assert_eq!(controller.folders().len(), 1);
            assert!(!controller.folders()[0].collapsed);

            let folder_sessions: Vec<_> = controller
                .sessions()
                .iter()
                .filter(|s| s.folder_id.as_deref() == Some("folder-workspace"))
                .collect();
            let root_sessions: Vec<_> = controller
                .sessions()
                .iter()
                .filter(|s| s.folder_id.is_none())
                .collect();
            assert_eq!(folder_sessions.len(), 4);
            assert_eq!(root_sessions.len(), 2);

            let alpha = controller
                .sessions()
                .iter()
                .find(|s| s.title == "Alpha Ecosystem")
                .ok_or_else(|| CoreError::backend("test", "missing Alpha Ecosystem session"))?;
            assert_eq!(controller.active_session_id(), Some(alpha.id));
            assert_eq!(alpha.status, SessionStatus::Running);
            assert_eq!(alpha.telemetry.context_used_percent, Some(42));
            assert_eq!(alpha.telemetry.active_subagents, Some(3));
            assert_eq!(alpha.detected_agent, DetectedAgentKind::ClaudeCode);
            assert_eq!(
                alpha.linked_ticket_id,
                Some(TicketId::new("acme/alpha#101"))
            );

            let billing = controller
                .sessions()
                .iter()
                .find(|s| s.title == "Billing API")
                .ok_or_else(|| CoreError::backend("test", "missing Billing API session"))?;
            assert_eq!(billing.status, SessionStatus::NeedsAttention);
            assert!(billing.unread_attention);

            let docs = controller
                .sessions()
                .iter()
                .find(|s| s.title == "Docs Site")
                .ok_or_else(|| CoreError::backend("test", "missing Docs Site session"))?;
            assert_eq!(docs.status, SessionStatus::Stopped);

            let migration = controller
                .sessions()
                .iter()
                .find(|s| s.title == "Migration Runner")
                .ok_or_else(|| CoreError::backend("test", "missing Migration Runner session"))?;
            assert_eq!(migration.status, SessionStatus::Error);
            assert_eq!(migration.host_id, HostId::new("devbox"));

            assert_eq!(
                built
                    .runtime
                    .session_backend()
                    .remote_connection_status(&HostId::new("devbox")),
                Some(RemoteConnectionStatus::Connected)
            );

            let discovered = built.runtime.all_discovered_artifacts();
            assert_eq!(discovered.len(), 2);
            assert!(
                discovered
                    .iter()
                    .any(|item| item.title == "Architecture Overview")
            );
            assert!(discovered.iter().any(|item| item.title == "Latency Report"));

            let visible = built
                .runtime
                .active_visible_text()?
                .ok_or_else(|| CoreError::backend("test", "missing active visible text"))?;
            assert!(visible.contains("Running verification suite"));
            assert!(visible.contains("->"));
            assert!(visible.contains("=>"));
            assert!(visible.contains("!=="));
        }

        for path in &artifact_paths {
            assert!(
                !path.exists(),
                "expected temp HTML artifact to be removed on fixture drop: {}",
                path.display()
            );
        }

        Ok(())
    }

    #[test]
    fn ambient_sliver_fixed_phase_locks_deterministic_non_blank_frame() {
        let mut host =
            AmbientSliverHost::new(AmbientSliverState::new(true, Default::default()), true);
        host.set_fixed_phase_ms(DEFAULT_SIM_AMBIENT_PHASE_MS);
        assert_eq!(host.phase_ms(), DEFAULT_SIM_AMBIENT_PHASE_MS);
        assert!(host.is_paused());
        assert!(!host.should_animate_now());
        assert!(host.has_ready_frame());
        assert_eq!(host.next_frame_deadline_ms(50_000), None);
        assert!(!host.advance_frame_if_due(50_000));
        assert_eq!(host.phase_ms(), DEFAULT_SIM_AMBIENT_PHASE_MS);
    }

    #[test]
    fn showcase_fixture_uses_strictly_generic_paths_hosts_and_repo_slugs() -> Result<(), CoreError>
    {
        let fixture = SimFixture::showcase()?;
        let allowed_hosts = ["local", "devbox"];

        for remote in &fixture.remote_hosts {
            assert!(
                allowed_hosts.contains(&remote.id.as_str()),
                "unexpected remote host id: {}",
                remote.id
            );
            assert!(
                allowed_hosts.contains(&remote.ssh_alias.as_str()),
                "unexpected remote ssh alias: {}",
                remote.ssh_alias
            );
        }

        for session in &fixture.sessions {
            assert!(
                allowed_hosts.contains(&session.host_id.as_str()),
                "unexpected session host id: {}",
                session.host_id
            );
            assert!(
                session.working_directory.starts_with("/workspace/")
                    || session.working_directory.starts_with("/srv/workspace/"),
                "session cwd must stay inside generic workspace root: {}",
                session.working_directory
            );
        }

        assert!(
            fixture.tickets_repo.to_string().starts_with("acme/"),
            "tickets repo must use generic acme/* slug: {}",
            fixture.tickets_repo
        );
        for ticket in &fixture.tickets {
            assert!(
                ticket.id.as_str().starts_with("acme/"),
                "ticket id must use generic acme/* slug: {}",
                ticket.id
            );
            assert!(
                ticket.url.starts_with("https://github.com/acme/"),
                "ticket url must use generic acme/* slug: {}",
                ticket.url
            );
        }

        for entry in &fixture.session_history {
            assert!(
                allowed_hosts.contains(&entry.host_id.as_str()),
                "unexpected history host id: {}",
                entry.host_id
            );
            if let Some(cwd) = entry.working_directory.as_deref() {
                assert!(
                    cwd.starts_with("/workspace/") || cwd.starts_with("/srv/workspace/"),
                    "history cwd must stay inside generic workspace root: {cwd}"
                );
            }
        }

        let mut serialized = String::new();
        serialized.push_str(&fixture.local_host_label);
        for remote in &fixture.remote_hosts {
            serialized.push_str(&remote.label);
            serialized.push_str(&remote.ssh_alias);
        }
        for folder in &fixture.folders {
            serialized.push_str(&folder.name);
        }
        for session in &fixture.sessions {
            serialized.push_str(&session.title);
            serialized.push_str(&session.working_directory);
            serialized.push_str(&session.terminal_output);
        }
        for ticket in &fixture.tickets {
            serialized.push_str(&ticket.title);
            serialized.push_str(&ticket.body);
            serialized.push_str(&ticket.url);
            for assignee in &ticket.assignees {
                serialized.push_str(assignee);
            }
            if let Some(author) = ticket.author.as_deref() {
                serialized.push_str(author);
            }
        }
        for entry in &fixture.session_history {
            serialized.push_str(&entry.title);
            if let Some(cwd) = entry.working_directory.as_deref() {
                serialized.push_str(cwd);
            }
        }
        for snapshot in fixture.system_metrics.values() {
            for proc_entry in &snapshot.top_processes {
                serialized.push_str(&proc_entry.name);
            }
            for volume in &snapshot.storage {
                serialized.push_str(&volume.mount_point);
            }
        }
        let serialized_lower = serialized.to_ascii_lowercase();
        for env_key in ["USER", "HOME"] {
            if let Ok(value) = std::env::var(env_key) {
                let needle = value.trim().to_ascii_lowercase();
                // Skip generic CI runner usernames (e.g. GitHub Actions `USER=runner`) that collide with prose.
                if needle.len() >= 3 && !(env_key == "USER" && needle == "runner") {
                    assert!(
                        !serialized_lower.contains(&needle),
                        "showcase fixture must never embed runtime {env_key} value"
                    );
                }
            }
        }

        Ok(())
    }
}
