use std::collections::BTreeMap;
use std::path::Path;

use crate::domain::SessionId;
use crate::owo_ui::{MuxBuiltInSurface, OwOUiSurface};

/// Environment variable exposing the coupled Browser/Product `SessionId` to its paired Agent PTY.
pub const OWO_COUPLED_SESSION_ID_ENV: &str = "OWO_COUPLED_SESSION_ID";
/// Environment variable exposing the coupled surface kind (`pixel`, `engine`, `print`, etc.).
pub const OWO_COUPLED_SURFACE_ENV: &str = "OWO_COUPLED_SURFACE";
/// Environment variable exposing the live active URL of the coupled Browser/Product session.
pub const OWO_COUPLED_URL_ENV: &str = "OWO_COUPLED_URL";
/// Environment variable exposing the OwO Mux `control.sock` path to the coupled Agent PTY.
pub const OWO_MUX_CONTROL_SOCK_ENV: &str = "OWO_MUX_CONTROL_SOCK";

/// Canonical coupled Browser / OwO Product surface classification for 1:1 Agent Driver spawning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoupledSurfaceKind {
    /// OwO Pixel canvas and sprite editor (`owo-ui://pixel/`).
    Pixel,
    /// OwO Engine game and simulation studio (`owo-ui://engine/`).
    Engine,
    /// OwO Print queue and slicer surface (`owo-ui://print/`).
    Print,
    /// OwO Maker CAD and fabrication surface (`owo-ui://maker/`).
    Maker,
    /// OwO Control configuration, settings, install, and approvals surface (`owo-ui://config/`, `owo-ui://mux/`).
    Control,
    /// OwO Speak dictation and vault surface (`owo-ui://speak/`).
    Speak,
    /// OwO Room collaborative session surface (`owo-ui://room/`).
    Room,
    /// OwO Hardware device and probe surface (`owo-ui://hardware/`).
    Hardware,
    /// OwO Macros workflow automation surface (`owo-ui://macros/`).
    Macros,
    /// OwO Harness agent orchestration and audit surface (`owo-ui://harness/`).
    Harness,
    /// Local HTML / WASM artifact viewer (`owo-artifact://`).
    Artifact,
    /// Generic Unified Browser (`WKWebView`) or built-in `owo-mux://` surface.
    Browser,
}

impl CoupledSurfaceKind {
    /// Ordered list of all 12 canonical coupled surface kinds.
    pub const ALL: [Self; 12] = [
        Self::Pixel,
        Self::Engine,
        Self::Print,
        Self::Maker,
        Self::Control,
        Self::Speak,
        Self::Room,
        Self::Hardware,
        Self::Macros,
        Self::Harness,
        Self::Artifact,
        Self::Browser,
    ];

    /// Parses a canonical coupled surface slug (`pixel|engine|print|maker|control|speak|room|hardware|macros|harness|artifact|browser`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pixel" => Some(Self::Pixel),
            "engine" => Some(Self::Engine),
            "print" => Some(Self::Print),
            "maker" => Some(Self::Maker),
            "control" | "config" | "mux" | "install" | "approve" => Some(Self::Control),
            "speak" => Some(Self::Speak),
            "room" => Some(Self::Room),
            "hardware" => Some(Self::Hardware),
            "macros" => Some(Self::Macros),
            "harness" => Some(Self::Harness),
            "artifact" => Some(Self::Artifact),
            "browser" => Some(Self::Browser),
            _ => None,
        }
    }

    /// Lowercase wire identifier injected into `OWO_COUPLED_SURFACE`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pixel => "pixel",
            Self::Engine => "engine",
            Self::Print => "print",
            Self::Maker => "maker",
            Self::Control => "control",
            Self::Speak => "speak",
            Self::Room => "room",
            Self::Hardware => "hardware",
            Self::Macros => "macros",
            Self::Harness => "harness",
            Self::Artifact => "artifact",
            Self::Browser => "browser",
        }
    }

    /// Human-readable surface label used in coupled-driver titles and context prompts.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pixel => "OwO Pixel",
            Self::Engine => "OwO Engine",
            Self::Print => "OwO Print",
            Self::Maker => "OwO Maker",
            Self::Control => "OwO Control",
            Self::Speak => "OwO Speak",
            Self::Room => "OwO Room",
            Self::Hardware => "OwO Hardware",
            Self::Macros => "OwO Macros",
            Self::Harness => "OwO Harness",
            Self::Artifact => "Artifact",
            Self::Browser => "Browser",
        }
    }

    /// Maps an `OwOUiSurface` to its canonical `CoupledSurfaceKind`.
    pub const fn from_owo_ui_surface(surface: OwOUiSurface) -> Self {
        match surface {
            OwOUiSurface::Pixel => Self::Pixel,
            OwOUiSurface::Engine => Self::Engine,
            OwOUiSurface::Print => Self::Print,
            OwOUiSurface::Maker => Self::Maker,
            OwOUiSurface::Config
            | OwOUiSurface::Mux
            | OwOUiSurface::Install
            | OwOUiSurface::Approve => Self::Control,
            OwOUiSurface::Speak => Self::Speak,
            OwOUiSurface::Room => Self::Room,
            OwOUiSurface::Hardware => Self::Hardware,
            OwOUiSurface::Macros => Self::Macros,
            OwOUiSurface::Harness => Self::Harness,
        }
    }

    /// Maps a built-in `MuxBuiltInSurface` (`owo-mux://`) to its coupled surface kind.
    pub const fn from_built_in_surface(_surface: MuxBuiltInSurface) -> Self {
        Self::Browser
    }

    /// Classifies an arbitrary session URL (`owo-ui://`, `owo-artifact://`, `owo-mux://`, `http(s)://`, etc.).
    pub fn from_url(url: &str) -> Self {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("owo-ui://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            if let Some(parsed) = Self::parse(authority) {
                return parsed;
            }
        }
        if lower.starts_with("owo-artifact://") {
            return Self::Artifact;
        }
        Self::Browser
    }

    /// Concise summary of the surface-specific MCP tools available to the coupled Agent Driver.
    pub const fn surface_mcp_tools_summary(self) -> &'static str {
        match self {
            Self::Pixel => {
                "OwO Pixel MCP canvas, stroke, brush, palette, and layer tools (draw directly on this Pixel canvas without asking which session to target)"
            }
            Self::Engine => {
                "OwO Engine MCP scene, entity, asset, shader, and playtest tools (act directly on this Engine project)"
            }
            Self::Print => {
                "OwO Print MCP printer, queue, slicer, and job tools (operate directly on this Print session)"
            }
            Self::Maker => {
                "OwO Maker MCP CAD, geometry, DFM, and fabrication tools (operate directly on this Maker workspace)"
            }
            Self::Control => {
                "OwO Control MCP config, theme, policy, and settings tools (inspect and update this Control surface directly)"
            }
            Self::Speak => {
                "OwO Speak MCP dictation, transcript, and vault tools (operate directly on this Speak session)"
            }
            Self::Room => {
                "OwO Room MCP collaborative room, presence, and share tools (operate directly on this Room session)"
            }
            Self::Hardware => {
                "OwO Hardware MCP device, probe, and telemetry tools (operate directly on this Hardware session)"
            }
            Self::Macros => {
                "OwO Macros MCP workflow, trigger, and automation tools (operate directly on this Macros session)"
            }
            Self::Harness => {
                "OwO Harness MCP ticket, audit, and orchestration tools (operate directly on this Harness session)"
            }
            Self::Artifact => {
                "OwO Mux artifact inspection tools alongside Tier 1 browser.* DOM and screenshot tools"
            }
            Self::Browser => {
                "Tier 1 browser.* DOM, navigation, click, type, eval, and screenshot tools targeting this Browser session"
            }
        }
    }
}

/// Input metadata describing a Browser / Product session whose coupled Agent PTY is being spawned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoupledDriverContext {
    /// Owning Browser / Product `SessionId`.
    pub session_id: SessionId,
    /// Canonical surface classification for `OWO_COUPLED_SURFACE` and tool guidance.
    pub surface: CoupledSurfaceKind,
    /// Live session URL injected into `OWO_COUPLED_URL`.
    pub url: String,
    /// Active OwO Mux `control.sock` path injected into `OWO_MUX_CONTROL_SOCK`.
    pub control_socket_path: Option<String>,
    /// Display title of the Browser / Product session.
    pub session_title: String,
    /// Explicit session `cwd` / repo workspace when attached.
    pub session_cwd: Option<String>,
    /// Optional matching product workspace path when configured.
    pub product_workspace: Option<String>,
}

/// Deterministic spawn specification for a 1:1 session-scoped coupled Agent PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoupledDriverSpawnSpec {
    /// Display title recorded on the hidden coupled driver PTY session.
    pub title: String,
    /// Resolved non-`/tmp` working directory for the coupled agent process.
    pub working_directory: String,
    /// Structured `OWO_COUPLED_*` and `OWO_MUX_CONTROL_SOCK` environment variables.
    pub env: BTreeMap<String, String>,
    /// Concise deterministic context prompt naming the exact session, URL, Tier 1 `browser.*` tools, and surface MCP tools.
    pub context_prompt: String,
}

/// Returns `true` when `path` targets `/tmp` or `/private/tmp` (disallowed for coupled agent workspaces).
fn is_disallowed_tmp_workspace(path: &str) -> bool {
    let trimmed = path.trim().trim_end_matches('/');
    trimmed == "/tmp"
        || trimmed.starts_with("/tmp/")
        || trimmed == "/private/tmp"
        || trimmed.starts_with("/private/tmp/")
}

/// Resolves the coupled agent working directory in priority order:
/// (a) explicit session `cwd`, (b) configured product workspace, (c) `~/.owo/sessions/<session_id>/` (never `/tmp`).
pub fn resolve_coupled_driver_workspace(
    session_id: SessionId,
    session_cwd: Option<&str>,
    product_workspace: Option<&str>,
    home_dir: Option<&Path>,
) -> String {
    for candidate in [session_cwd, product_workspace].into_iter().flatten() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && !is_disallowed_tmp_workspace(trimmed) {
            return trimmed.to_string();
        }
    }
    let id = session_id.raw();
    match home_dir.and_then(|dir| dir.to_str()).map(str::trim) {
        Some(home) if !home.is_empty() && !is_disallowed_tmp_workspace(home) => {
            format!("{}/.owo/sessions/{id}", home.trim_end_matches('/'))
        }
        _ => format!("~/.owo/sessions/{id}"),
    }
}

/// Builds the concise, deterministic coupled-driver context prompt identifying the exact session,
/// surface, URL, Tier 1 `browser.*` tools, and surface-specific MCP tools.
pub fn build_coupled_driver_context_prompt(context: &CoupledDriverContext) -> String {
    let session_id = context.session_id.raw();
    let surface_slug = context.surface.as_str();
    let surface_label = context.surface.label();
    let url = if context.url.trim().is_empty() {
        format!("owo-ui://{surface_slug}/")
    } else {
        context.url.trim().to_string()
    };
    let surface_tools = context.surface.surface_mcp_tools_summary();
    format!(
        "You are the dedicated OwO Mux Coupled Agent Driver for session {session_id} ({surface_label}, surface={surface_slug}, url={url}). \
         Env vars OWO_COUPLED_SESSION_ID={session_id}, OWO_COUPLED_SURFACE={surface_slug}, OWO_COUPLED_URL={url}, and OWO_MUX_CONTROL_SOCK are pre-bound. \
         Use Tier 1 browser.* tools (browser.navigate, browser.snapshot, browser.click, browser.type, browser.eval, browser.screenshot) and {surface_tools}. \
         Act directly on session {session_id} immediately without asking which session to target."
    )
}

/// Builds the complete `CoupledDriverSpawnSpec` (title, workspace, env vars, context prompt) for `context`.
pub fn build_coupled_driver_spawn_spec(
    context: &CoupledDriverContext,
    home_dir: Option<&Path>,
) -> CoupledDriverSpawnSpec {
    let working_directory = resolve_coupled_driver_workspace(
        context.session_id,
        context.session_cwd.as_deref(),
        context.product_workspace.as_deref(),
        home_dir,
    );
    let url = if context.url.trim().is_empty() {
        format!("owo-ui://{}/", context.surface.as_str())
    } else {
        context.url.trim().to_string()
    };
    let mut env = BTreeMap::new();
    env.insert(
        OWO_COUPLED_SESSION_ID_ENV.to_string(),
        context.session_id.raw().to_string(),
    );
    env.insert(
        OWO_COUPLED_SURFACE_ENV.to_string(),
        context.surface.as_str().to_string(),
    );
    env.insert(OWO_COUPLED_URL_ENV.to_string(), url);
    if let Some(sock) = context
        .control_socket_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        env.insert(OWO_MUX_CONTROL_SOCK_ENV.to_string(), sock.to_string());
    }
    let trimmed_title = context.session_title.trim();
    let title = if trimmed_title.is_empty() {
        format!("Agent Driver · {}", context.surface.label())
    } else {
        format!("Agent Driver · {trimmed_title}")
    };
    let context_prompt = build_coupled_driver_context_prompt(context);
    CoupledDriverSpawnSpec {
        title,
        working_directory,
        env,
        context_prompt,
    }
}
