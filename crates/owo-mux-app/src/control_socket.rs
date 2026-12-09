use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::ffi::{c_int, c_short, c_uint, c_void};
use std::fmt;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(target_os = "macos")]
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use owo_mux_core::{
    ActivePtyPidSnapshot, AmbientPreset, AttentionColorUpdate, BuddySpriteCommand, ControlCommand,
    ControlError, ControlPeerOrigin, ControlServer, CoreError, CycleDirection,
    DEFAULT_CONTROL_SOCKET_RELATIVE_PATH, DefaultSidebarMode, ExternalAppTarget, FocusTarget,
    HealthReport, HealthStatus, HostId, IconPackId, JSONRPC_INTERNAL_ERROR, JSONRPC_PARSE_ERROR,
    JsonValue, LayoutPreset, MAX_CONTROL_MESSAGE_BYTES, MAX_CURSOR_OPACITY_PERCENT,
    MAX_MINIMUM_CONTRAST_TENTHS, MAX_MOUSE_SCROLL_MULTIPLIER, MAX_SCROLLBACK_LIMIT_BYTES,
    MAX_SEND_KEY_EVENTS, MAX_SEND_KEYS_BYTES, MAX_TERMINAL_LINE_HEIGHT_PERCENT,
    MAX_TERMINAL_PADDING_PX, MCP_POLICY_FILENAME, MIN_CURSOR_OPACITY_PERCENT,
    MIN_MINIMUM_CONTRAST_TENTHS, MIN_MOUSE_SCROLL_MULTIPLIER, MIN_TERMINAL_LINE_HEIGHT_PERCENT,
    MIN_TERMINAL_PADDING_PX, McpApprovalQueue, McpConfig, McpPolicy, McpPolicyLoadOutcome,
    McpServer, NotificationSettingsUpdate, OwOUiSurface, OwOUiWebViewTarget, PopoverAction,
    RepoSlug, RightDrawerTab, ScreenshotWindow, SessionId, SessionStatus, SettingsTab, SidebarMode,
    SpeakTabMode, StagedApprovalCard, StatusBarSettingsUpdate, TerminalClipboardWritePolicy,
    TerminalCursorStyle, TerminalPalettePreset, TerminalSettingsUpdate, ThemeOverrides,
    ThemePreset, TicketId, TicketState, ToastActionRequest, ToastId, ToastKind, UiHeartbeat,
    UiNavigationTarget, classify_peer_origin_with_session, current_epoch_ms,
    decode_control_health_response, decode_control_socket_response, encode_control_ctl_request,
    encode_control_health_request, encode_control_socket_request,
    encode_control_watch_stage_request, ensure_private_directory_strict, expand_tilde_path,
    handle_control_socket_line_with_approvals,
    handle_control_socket_line_with_health_origin_and_session, is_valid_agent_command,
    jsonrpc_error_line, load_default_mcp_policy, load_mcp_policy_from_path,
    parse_ambient_or_custom_arg, parse_attention_color_spec, parse_control_watch_stage_request,
    parse_default_sidebar_mode_arg, parse_hex_rgb_color, parse_json, parse_one_based_index_str,
    parse_panel_slot, parse_right_drawer_tab_arg, parse_session_id_str, parse_session_status,
    parse_sidebar_mode_arg, parse_terminal_font_size_f64, parse_terminal_key_name,
    parse_terminal_settings_update_strict, parse_theme_or_custom_palette_arg, parse_ticket_filter,
    parse_ticket_state, parse_toast_action_arg, parse_toast_auto_dismiss_secs_f64,
    session_id_to_json, validate_asset_id, validate_custom_ambient_id, validate_custom_palette_id,
    validate_external_app_subtitle, validate_font_family, validate_mux_app_id,
    validate_unix_socket_path, validate_wasm_panel_id, validate_workspace_preset_slug,
};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};
use crate::macos_window::StageRectHub;
use crate::owod_client::{OwodClientConfig, OwodClientHandle, should_auto_connect_owod};

/// Strict POSIX file permissions for `control.sock` (`rw-------`, user-only).
const CONTROL_SOCKET_MODE: u32 = 0o600;
/// POSIX group/other permission bits that must be zero on user-only sockets.
const GROUP_AND_OTHER_BITS: u32 = 0o077;
/// Maximum simultaneous general client connections accepted by `UnixControlListener` so no rogue caller can exhaust threads.
const MAX_CONCURRENT_CONTROL_CLIENTS: usize = 16;
/// Reserved overflow slots exclusively serving one-shot `"health"`/`"ping"` probes when all general
/// slots are saturated by blocked `tools/call` clients during a UI stall (`PROG-013`).
const MAX_HEALTH_OVERFLOW_CLIENTS: usize = 4;
/// Per-operation read/write timeout on `control.sock` streams so a stalled client never blocks cleanup.
const CONTROL_SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Tight read/write timeout for `owo-mux health` probes so a wedged listener can never hang the CLI (`PROG-013`).
pub const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Single-request JSON-RPC identifier sent by `UnixControlClient` over each socket round-trip.
const SOCKET_CLIENT_REQUEST_ID: i64 = 1;
/// Extra trailing framing bytes (`\r\n`) tolerated beyond `MAX_CONTROL_MESSAGE_BYTES` before stripping EOL.
const MAX_EOL_BYTES: usize = 2;
/// Environment variable overriding the macOS `screencapture` executable path for deterministic offline tests.
const SCREENCAPTURE_BIN_ENV: &str = "OWO_MUX_SCREENCAPTURE_BIN";
/// Canonical macOS system screenshot utility used as fallback or when `OWO_MUX_SCREENCAPTURE_BIN` is set.
const DEFAULT_SCREENCAPTURE_BIN: &str = "/usr/sbin/screencapture";
/// Relative cache directory under `$HOME` used for default screenshots when `--output` is omitted.
const DEFAULT_SCREENSHOT_RELATIVE_DIR: &str = "Library/Caches/owo-mux/screenshots";
/// Owner-only directory mode (`0o700`) enforced on default screenshot cache directories.
#[cfg(unix)]
const DEFAULT_SCREENSHOT_DIR_MODE: u32 = 0o700;
/// Owner-only file mode (`0o600`) enforced on atomically written screenshot PNG files (`PROG-051`).
#[cfg(unix)]
const SCREENSHOT_FILE_MODE: u32 = 0o600;
/// Monotonic counter generating collision-free sibling temp filenames for atomic PNG writes.
static SCREENSHOT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
/// Standard 8-byte PNG file signature validated on every captured screenshot.
const PNG_MAGIC_HEADER: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
/// Maximum number of `get_state` polls waiting for `windows.settings_window_id` after `--open` opens Settings.
const SETTINGS_WINDOW_ID_POLL_ATTEMPTS: usize = 10;
/// Delay between `get_state` polls when `--open` opens Settings before capturing a screenshot.
const SETTINGS_WINDOW_ID_POLL_DELAY: Duration = Duration::from_millis(50);
/// Actionable macOS Screen Recording TCC remediation guidance appended to screenshot failures.
const SCREEN_RECORDING_TCC_HINT: &str = "Grant Screen Recording access to your terminal/agent in System Settings -> Privacy & Security -> Screen & System Audio Recording and retry.";

/// Typed CLI parsing errors (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// A flag requiring a value was missing its argument or followed by another flag where disallowed.
    MissingValue(&'static str),
    /// A flag or positional argument failed validation.
    InvalidValue { flag: &'static str, message: String },
    /// A subcommand group (`owo-mux ctl`, `owo-mux ctl sessions`) was invoked without a leaf action.
    MissingSubcommand(&'static str),
    /// An unrecognized argument was passed to `owo-mux`, `owo-mux mcp`, `owo-mux health`, or `owo-mux ctl`.
    UnknownArgument {
        command: &'static str,
        argument: String,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingValue(flag) => write!(f, "missing value after `{flag}`"),
            Self::InvalidValue { flag, message } => {
                write!(f, "invalid value for `{flag}`: {message}")
            }
            Self::MissingSubcommand(command) => {
                write!(f, "missing subcommand for `{command}`")
            }
            Self::UnknownArgument { command, argument } => {
                write!(f, "unknown argument for `{command}`: `{argument}`")
            }
        }
    }
}

impl std::error::Error for CliError {}

/// Parsed CLI invocation for the `owo-mux` binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Launch the native macOS GPUI 4-panel desktop application.
    LaunchApp {
        allow_orchestrate: bool,
        socket_path: Option<PathBuf>,
    },
    /// Run the strictly opt-in stdio MCP JSON-RPC 2.0 server proxying to `control.sock`.
    Mcp {
        allow_orchestrate: bool,
        socket_path: Option<PathBuf>,
        config_path: Option<PathBuf>,
    },
    /// Probe the running OwO Mux desktop app's non-blocking health endpoint and print JSON (`PROG-012`, `PROG-013`).
    Health { socket_path: Option<PathBuf> },
    /// Execute a native local CLI control command against the running desktop app over `control.sock` (`PROG-010`, `PROG-012`).
    Ctl {
        command: ControlCommand,
        socket_path: Option<PathBuf>,
    },
    /// Stream zero-polling center-stage rect/visibility NDJSON updates for a Session over `control.sock`.
    WatchStage {
        session_id: SessionId,
        socket_path: Option<PathBuf>,
    },
    /// Print CLI usage and exit cleanly.
    Help,
}

/// Returns concise CLI usage text covering desktop launch, `mcp`, `health`, and every `ctl` subcommand.
pub fn cli_usage_text() -> &'static str {
    "Usage:
  owo-mux [--allow-orchestrate] [--socket <path>]
  owo-mux mcp [--allow-orchestrate] [--socket <path>] [--config <path>]
  owo-mux health [--socket <path>]
  owo-mux ctl [--socket <path>] <subcommand> [options]

Control Subcommands (JSON on stdout, typed error JSON + nonzero exit on failure):
  owo-mux ctl state
  owo-mux ctl activate
  owo-mux ctl quit
  owo-mux ctl sessions list [--host <id>] [--status <running|needs_attention|stopped|error>]
  owo-mux ctl sessions focus (<id> | --index <1..N>) [--no-activate]
  owo-mux ctl sessions cycle (next | prev) [--no-activate]
  owo-mux ctl sessions next-attention [--no-activate]
  owo-mux ctl sessions create [--host <id>] [--title <t>] [--cwd <dir>] [--program <p>] [--arg <a>]... [--no-activate]
  owo-mux ctl sessions close [<id>]
  owo-mux ctl session register-app --title <title> [--bundle-id <id>] [--app-name <name>] [--pid <pid>] [--surface <surface>[/<path>]] [--folder <folder>] [--adopt-session <id>]
  owo-mux ctl session release-app --id <session_id>
  owo-mux ctl session set-status --id <session_id> --status <running|needs_attention|error|stopped> [--subtitle <text>]
  owo-mux ctl session stage-rect --id <session_id>
  owo-mux ctl session watch-stage --id <session_id>
  owo-mux ctl app list
  owo-mux ctl app launch (--id <app_id> | <app_id>)
  owo-mux ctl send [--session <id>] [--text <str>] [--paste] [--enter] [--key <name>]...
  owo-mux ctl read [--session <id>]
  owo-mux ctl panels list
  owo-mux ctl panels toggle <sidebar|buddies|terminal|tickets|artifact>
  owo-mux ctl panels set-layout [--preset <default|focus|review>] [--sidebar <bool>] [--buddies <bool>] [--tickets <bool>] [--artifact <bool>]
  owo-mux ctl panels reset-layout
  owo-mux ctl theme set <owo-brass|midnight|nord|gruvbox|catppuccin|tokyo_night|monochrome_dark|slate-light|monochrome_light|custom_id>
  owo-mux ctl palettes list
  owo-mux ctl palettes create (--file <json_path> | --json <json> | --id <id> [--label <l>] [--base <preset>] [--color <token=#RRGGBB>]...) [--activate]
  owo-mux ctl palettes delete <id>
  owo-mux ctl ambients list
  owo-mux ctl ambients create (--file <json_path> | --json <json>) [--activate]
  owo-mux ctl ambients delete <id>
  owo-mux ctl buddies list
  owo-mux ctl buddies create (--file <json_path> | --json <json>) [--session <id> | --apply-to-all]
  owo-mux ctl buddies delete <id>
  owo-mux ctl buddies use <id> (--session <id> | --all)
  owo-mux ctl keep-alive status
  owo-mux ctl keep-alive toggle
  owo-mux ctl keep-alive popover (open | close | toggle)
  owo-mux ctl artifact open (--url <url> | --path <path>) [--title <t>]
  owo-mux ctl artifact reload [--panel <id>]
  owo-mux ctl artifact close
  owo-mux ctl wasm register --id <id> [--title <t>] --path <wasm_dir> [--no-open]
  owo-mux ctl tickets list [--state <frontier|active|blocked|closed>] [--repo <owner/repo>]
  owo-mux ctl tickets filter (all | current-repo | frontier | active | blocked)
  owo-mux ctl tickets refresh
  owo-mux ctl tickets focus <ticket_id> [--no-activate]
  owo-mux ctl tickets dispatch <ticket_id> [--host <id>] [--agent <profile|cmd>]
  owo-mux ctl tickets launcher (open <ticket_id> | select-host <id> | select-agent <profile|cmd> | confirm | cancel)
  owo-mux ctl settings get
  owo-mux ctl settings set|update [--theme <preset|custom_id>] [--attention-color <#RRGGBB|swatch|default>] [--icon-pack <owo_standard|agent>] [--custom-buddy <id|none>] [--apply-to-all] [--show-inline-buddies <bool>] [--default-sidebar-mode <expanded|condensed>] [--terminal-font-size <9..=28>] [--terminal-font-family <name>] [--terminal-line-height <100..=200>] [--terminal-ligatures <bool>] [--terminal-cursor-style <block|bar|underline|block_hollow>] [--terminal-cursor-blink <bool|default>] [--terminal-cursor-opacity <10..=100>] [--terminal-cursor-color <#RRGGBB|default>] [--terminal-cursor-text-color <#RRGGBB|default>] [--terminal-palette <preset>] [--terminal-bg <#RRGGBB|default>] [--terminal-fg <#RRGGBB|default>] [--terminal-selection-bg <#RRGGBB|default>] [--terminal-selection-fg <#RRGGBB|default>] [--terminal-bold-is-bright <bool>] [--terminal-min-contrast <1.0..=21.0>] [--terminal-padding-x <0..=48>] [--terminal-padding-y <0..=48>] [--terminal-scrollback-bytes <0..=104857600>] [--terminal-scroll-multiplier <1..=10>] [--terminal-copy-on-select <bool>] [--terminal-option-as-alt <bool>] [--terminal-mouse-hide-while-typing <bool>] [--terminal-predictive-echo <bool>] [--terminal-clipboard-write <allow|deny>] [--terminal-json <json>] [--reset-terminal] [--ambient-visible <bool>] [--ambient-preset <aurora_drift|liquid_plasma|breathing_moire|lava_flow|aquarium|space|assembly_line|corridor_crawl|torchlit_dungeon|custom_id>] [--dangerously-skip-permissions <bool>] [--confirm-close-session <bool>] [--keep-alive <bool>] [--debug-mode <bool>] [--toast-enabled <bool>] [--bell-enabled <bool>] [--auto-dismiss <bool>] [--auto-dismiss-secs <2..=60>] [--notify-on-attention <bool>] [--notify-on-error <bool>] [--notify-on-info <bool>] [--toast-info-color <#RRGGBB|swatch|default>] [--toast-attention-color <#RRGGBB|swatch|default>] [--toast-error-color <#RRGGBB|swatch|default>] [--toast-success-color <#RRGGBB|swatch|default>] [--status-bar-visible <bool>] [--status-bar-show-context-window <bool>] [--status-bar-show-5h-quota <bool>] [--status-bar-show-7d-quota <bool>] [--status-bar-show-pace <bool>] [--status-bar-show-subagents <bool>] [--status-bar-show-folder <bool>] [--status-bar-show-audit-button <bool>] [--status-bar-show-system-summary <bool>] [--speak-tab-mode <auto|always|hidden>] [--control-tile-hidden <bool>] [--local-buddy-pack <pack_id>]
  owo-mux ctl settings import-ghostty [--path <file>] [--dry-run]
  owo-mux ctl settings terminal-themes
  owo-mux ctl hosts add <id> --ssh <alias|user@host> [--label <l>] [--tmux-session <name>] [--cwd <dir>]
  owo-mux ctl hosts remove <id> --yes
  owo-mux ctl addons (install | uninstall) <speak|control|hardware|harness> [--yes (required for uninstall)]
  owo-mux ctl toast send [--kind <info|attention|error|success>] --title <text> [--body <text>] [--session <id>] [--action <open_settings|configure>] [--action-label <text>]
  owo-mux ctl toast dismiss [<toast_id>]
  owo-mux ctl ui open --surface <config|mux|speak|hardware|macros|maker|harness|install|approve|print> [--path <route>]
  owo-mux ctl ui close
  owo-mux ctl ui settings (open [--tab <appearance|terminal|workspace|alerts|hosts>] | close)
  owo-mux ctl ui kanban (open | close)
  owo-mux ctl ui system-monitor (open | close)
  owo-mux ctl ui session-tracker (open | close)
  owo-mux ctl ui ticket-detail (open --ticket <ticket_id> | close)
  owo-mux ctl ui runbook-popover (open --ticket <ticket_id> | close)
  owo-mux ctl ui command-palette (open [--query <text>] | close)
  owo-mux ctl ui icon-picker (open [--session <id>] | close)
  owo-mux ctl ui ambient-picker (open | close)
  owo-mux ctl ui debug-hud (open | close)
  owo-mux ctl ui sidebar-mode (expanded | condensed)
  owo-mux ctl ui right-tab (tickets | artifacts)
  owo-mux ctl ui borderless-fullscreen (on | off | toggle)
  owo-mux ctl debug hud [--open <bool>]
  owo-mux ctl debug bench
  owo-mux ctl screenshot [--window main|settings] [--open] [--output <path>]

Send Keys:
  Supported --key names: ctrl-<key> (e.g. ctrl-c, ctrl-d, ctrl-z), escape, tab, shift-tab,
  enter, backspace, space, up, down, left, right, home, end, page-up, page-down, insert,
  delete, f1..f12. Payload order: --text, then each --key in order, then --enter.

Options:
  --allow-orchestrate   Opt into cross-session orchestrate MCP tools (owo-mux / owo-mux mcp).
  --socket <path>       Override the 0o600 Unix control socket path (accepted anywhere after ctl).
  --config <path>       Override ~/.config/owo/mux.toml (mcp subcommand).
  -h, --help            Print this help message."
}

/// Parses `std::env::args()` into a validated `CliCommand`, ignoring macOS LaunchServices `-psn_*` args
/// in desktop launch mode and rejecting unknown flags loudly (`PROG-075`).
pub fn parse_cli_args<I>(args: I) -> Result<CliCommand, CliError>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let _program_name = iter.next();
    let mut remaining: Vec<String> = iter.collect();

    if remaining.is_empty() {
        return Ok(CliCommand::LaunchApp {
            allow_orchestrate: false,
            socket_path: None,
        });
    }

    let first_arg = remaining.first().map(String::as_str);
    if first_arg == Some("ctl") {
        remaining.remove(0);
        return parse_ctl_args(remaining);
    }

    let is_mcp = first_arg == Some("mcp");
    let is_health = first_arg == Some("health");
    if is_mcp || is_health {
        remaining.remove(0);
    }

    let command_name = if is_mcp {
        "owo-mux mcp"
    } else if is_health {
        "owo-mux health"
    } else {
        "owo-mux"
    };
    let mut allow_orchestrate = false;
    let mut socket_path = None;
    let mut config_path = None;
    let mut cursor = remaining.into_iter();

    while let Some(arg) = cursor.next() {
        if !is_mcp && !is_health && arg.starts_with("-psn_") {
            // macOS LaunchServices injects `-psn_0_<digits>` when opening `.app` bundles from Finder/Dock.
            continue;
        }
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if !is_health && arg == "--allow-orchestrate" {
            allow_orchestrate = true;
            continue;
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, false)? {
            continue;
        }
        if is_mcp && try_consume_path_flag(&arg, "--config", &mut cursor, &mut config_path, false)?
        {
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: command_name,
            argument: arg,
        });
    }

    if is_mcp {
        Ok(CliCommand::Mcp {
            allow_orchestrate,
            socket_path,
            config_path,
        })
    } else if is_health {
        Ok(CliCommand::Health { socket_path })
    } else {
        Ok(CliCommand::LaunchApp {
            allow_orchestrate,
            socket_path,
        })
    }
}

/// Result of scanning leading `--help` / `--socket` options before a subcommand token (`RULE-027`).
enum SubcommandScan {
    /// Caller passed `-h` or `--help`, so CLI parsing should print usage and exit.
    Help,
    /// First non-flag positional subcommand token encountered after leading options.
    Token(String),
}

/// Consumes leading `--help` and `--socket` options from `cursor` and returns the next positional subcommand token,
/// failing with `CliError::UnknownArgument` on unrecognized flags or `CliError::MissingSubcommand` when exhausted.
fn consume_subcommand_token(
    command_name: &'static str,
    cursor: &mut std::vec::IntoIter<String>,
    socket_path: &mut Option<PathBuf>,
) -> Result<SubcommandScan, CliError> {
    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(SubcommandScan::Help);
        }
        if try_consume_socket_flag(&arg, cursor, socket_path, true)? {
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::UnknownArgument {
                command: command_name,
                argument: arg,
            });
        }
        return Ok(SubcommandScan::Token(arg));
    }
    Err(CliError::MissingSubcommand(command_name))
}

/// Parses `owo-mux ctl ...` arguments into a validated `CliCommand::Ctl` or `CliCommand::Help`.
fn parse_ctl_args(args: Vec<String>) -> Result<CliCommand, CliError> {
    let mut socket_path: Option<PathBuf> = None;
    let mut cursor = args.into_iter();
    let subcommand = match consume_subcommand_token("owo-mux ctl", &mut cursor, &mut socket_path)? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };

    match subcommand.as_str() {
        "state" => parse_ctl_no_arg_command(
            "owo-mux ctl state",
            ControlCommand::GetState,
            cursor,
            socket_path,
        ),
        "activate" => parse_ctl_no_arg_command(
            "owo-mux ctl activate",
            ControlCommand::Activate,
            cursor,
            socket_path,
        ),
        "quit" => parse_ctl_no_arg_command(
            "owo-mux ctl quit",
            ControlCommand::Quit,
            cursor,
            socket_path,
        ),
        "session" | "sessions" => parse_ctl_sessions_args(cursor, socket_path),
        "app" | "apps" => parse_ctl_apps_args(cursor, socket_path),
        "preset" | "presets" => parse_ctl_presets_args(cursor, socket_path),
        "send" => parse_ctl_send_args(cursor, socket_path),
        "read" => parse_ctl_read_args(cursor, socket_path),
        "panels" => parse_ctl_panels_args(cursor, socket_path),
        "theme" => parse_ctl_theme_args(cursor, socket_path),
        "palettes" => parse_ctl_palettes_args(cursor, socket_path),
        "ambients" => parse_ctl_ambients_args(cursor, socket_path),
        "buddies" => parse_ctl_buddies_args(cursor, socket_path),
        "keep-alive" => parse_ctl_keep_alive_args(cursor, socket_path),
        "artifact" => parse_ctl_artifact_args(cursor, socket_path),
        "wasm" => parse_ctl_wasm_args(cursor, socket_path),
        "tickets" => parse_ctl_tickets_args(cursor, socket_path),
        "settings" => parse_ctl_settings_args(cursor, socket_path),
        "hosts" => parse_ctl_tool_args(
            "owo-mux ctl hosts",
            &[
                ("add", "add_remote_host", "host_id"),
                ("remove", "remove_remote_host", "host_id"),
            ],
            cursor,
            socket_path,
        ),
        "addons" => parse_ctl_tool_args(
            "owo-mux ctl addons",
            &[
                ("install", "manage_addon", "addon"),
                ("uninstall", "manage_addon", "addon"),
            ],
            cursor,
            socket_path,
        ),
        "toast" => parse_ctl_toast_args(cursor, socket_path),
        "ui" => parse_ctl_ui_args(cursor, socket_path),
        "debug" => parse_ctl_debug_args(cursor, socket_path),
        "screenshot" => parse_ctl_screenshot_args(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl",
            argument: subcommand,
        }),
    }
}

/// Parses zero-argument `owo-mux ctl` subcommands (such as `state`, `activate`, `quit`, `panels list`, `keep-alive status`), accepting only `--socket` and `--help`.
fn parse_ctl_no_arg_command(
    command_name: &'static str,
    command: ControlCommand,
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: command_name,
            argument: arg,
        });
    }
    Ok(CliCommand::Ctl {
        command,
        socket_path,
    })
}

/// Parses `owo-mux ctl app[s] <list|launch> ...`.
fn parse_ctl_apps_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action = match consume_subcommand_token("owo-mux ctl app", &mut cursor, &mut socket_path)? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };

    match action.as_str() {
        "list" => parse_ctl_no_arg_command(
            "owo-mux ctl app list",
            ControlCommand::ListConfiguredApps,
            cursor,
            socket_path,
        ),
        "launch" => parse_ctl_app_launch(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl app",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl app launch (--id <app_id> | <app_id>)`.
fn parse_ctl_app_launch(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut app_id: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--id", &mut cursor)? {
            reject_duplicate_option(&app_id, "--id")?;
            let validated = validate_mux_app_id(&value).map_err(|err| CliError::InvalidValue {
                flag: "--id",
                message: err.to_string(),
            })?;
            app_id = Some(validated);
            continue;
        }
        if !arg.starts_with('-') {
            if app_id.is_some() {
                return Err(CliError::UnknownArgument {
                    command: "owo-mux ctl app launch",
                    argument: arg,
                });
            }
            let validated = validate_mux_app_id(&arg).map_err(|err| CliError::InvalidValue {
                flag: "--id",
                message: err.to_string(),
            })?;
            app_id = Some(validated);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl app launch",
            argument: arg,
        });
    }

    let app_id = app_id.ok_or(CliError::MissingValue("--id"))?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::LaunchConfiguredApp { app_id },
        socket_path,
    })
}

/// Parses `owo-mux ctl preset[s] <list|launch|save> ...`.
fn parse_ctl_presets_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl presets", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };

    match action.as_str() {
        "list" => parse_ctl_no_arg_command(
            "owo-mux ctl presets list",
            ControlCommand::ListPresets,
            cursor,
            socket_path,
        ),
        "launch" => parse_ctl_preset_launch(cursor, socket_path),
        "save" => parse_ctl_preset_save(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl presets",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl presets launch (--slug <slug> | <slug>)`.
fn parse_ctl_preset_launch(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut slug: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--slug" {
            let raw = cursor.next().ok_or(CliError::MissingValue("--slug"))?;
            let validated =
                validate_workspace_preset_slug(&raw).map_err(|err| CliError::InvalidValue {
                    flag: "--slug",
                    message: err.to_string(),
                })?;
            slug = Some(validated);
            continue;
        }
        if !arg.starts_with('-') {
            if slug.is_some() {
                return Err(CliError::UnknownArgument {
                    command: "owo-mux ctl presets launch",
                    argument: arg,
                });
            }
            let validated =
                validate_workspace_preset_slug(&arg).map_err(|err| CliError::InvalidValue {
                    flag: "--slug",
                    message: err.to_string(),
                })?;
            slug = Some(validated);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl presets launch",
            argument: arg,
        });
    }

    let slug = slug.ok_or(CliError::MissingValue("--slug"))?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::LaunchPreset { slug },
        socket_path,
    })
}

/// Parses `owo-mux ctl presets save (--slug <slug> | <slug>) [--label <label>]`.
fn parse_ctl_preset_save(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut slug: Option<String> = None;
    let mut label: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--slug" {
            let raw = cursor.next().ok_or(CliError::MissingValue("--slug"))?;
            let validated =
                validate_workspace_preset_slug(&raw).map_err(|err| CliError::InvalidValue {
                    flag: "--slug",
                    message: err.to_string(),
                })?;
            slug = Some(validated);
            continue;
        }
        if arg == "--label" {
            let raw = cursor.next().ok_or(CliError::MissingValue("--label"))?;
            if raw.trim().is_empty() {
                return Err(CliError::InvalidValue {
                    flag: "--label",
                    message: "label must not be empty".into(),
                });
            }
            label = Some(raw);
            continue;
        }
        if !arg.starts_with('-') {
            if slug.is_some() {
                return Err(CliError::UnknownArgument {
                    command: "owo-mux ctl presets save",
                    argument: arg,
                });
            }
            let validated =
                validate_workspace_preset_slug(&arg).map_err(|err| CliError::InvalidValue {
                    flag: "--slug",
                    message: err.to_string(),
                })?;
            slug = Some(validated);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl presets save",
            argument: arg,
        });
    }

    let slug = slug.ok_or(CliError::MissingValue("--slug"))?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::SavePreset { slug, label },
        socket_path,
    })
}

/// Parses `owo-mux ctl sessions <list|focus|cycle|next-attention|create|close> ...`.
fn parse_ctl_sessions_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl sessions", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };

    match action.as_str() {
        "list" => parse_ctl_sessions_list(cursor, socket_path),
        "focus" => parse_ctl_sessions_focus(cursor, socket_path),
        "cycle" => parse_ctl_sessions_cycle(cursor, socket_path),
        "next-attention" => parse_ctl_sessions_next_attention(cursor, socket_path),
        "create" => parse_ctl_sessions_create(cursor, socket_path),
        "close" => parse_ctl_sessions_close(cursor, socket_path),
        "register-app" => parse_ctl_session_register_app(cursor, socket_path),
        "release-app" => parse_ctl_session_release_app(cursor, socket_path),
        "set-status" => parse_ctl_session_set_status(cursor, socket_path),
        "stage-rect" => parse_ctl_session_stage_rect(cursor, socket_path),
        "watch-stage" => parse_ctl_session_watch_stage(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl sessions",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl session register-app --title <title> [--bundle-id <id>] [--app-name <name>] [--pid <pid>] [--surface <surface>[/<path>]] [--folder <folder>] [--adopt-session <id>]`.
fn parse_ctl_session_register_app(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut title: Option<String> = None;
    let mut bundle_id: Option<String> = None;
    let mut app_name: Option<String> = None;
    let mut pid: Option<u32> = None;
    let mut surface: Option<OwOUiWebViewTarget> = None;
    let mut folder: Option<String> = None;
    let mut adopt_session_id: Option<SessionId> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_title_option(&arg, &mut cursor)? {
            reject_duplicate_option(&title, "--title")?;
            if value.chars().any(char::is_control) {
                return Err(CliError::InvalidValue {
                    flag: "--title",
                    message: "title cannot contain control characters".into(),
                });
            }
            title = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--bundle-id", &mut cursor)? {
            reject_duplicate_option(&bundle_id, "--bundle-id")?;
            bundle_id = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--app-name", &mut cursor)? {
            reject_duplicate_option(&app_name, "--app-name")?;
            app_name = Some(value);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--pid", &mut cursor)? {
            reject_duplicate_option(&pid, "--pid")?;
            let parsed = value
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|&num| num > 0)
                .ok_or_else(|| CliError::InvalidValue {
                    flag: "--pid",
                    message: format!("expected positive u32 pid, got `{value}`"),
                })?;
            pid = Some(parsed);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--surface", &mut cursor)? {
            reject_duplicate_option(&surface, "--surface")?;
            let parsed =
                ExternalAppTarget::parse_surface(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--surface",
                    message: err.to_string(),
                })?;
            surface = Some(parsed);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--folder", &mut cursor)? {
            reject_duplicate_option(&folder, "--folder")?;
            folder = Some(value);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--adopt-session", &mut cursor)? {
            reject_duplicate_option(&adopt_session_id, "--adopt-session")?;
            adopt_session_id = Some(parse_cli_session_id("--adopt-session", &value)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl session register-app",
            argument: arg,
        });
    }

    let title = title.ok_or(CliError::MissingValue("--title"))?;
    let validated = ExternalAppTarget::new_with_surface(bundle_id, app_name, pid, surface, None)
        .map_err(|err| CliError::InvalidValue {
            flag: "session register-app",
            message: err.to_string(),
        })?;

    Ok(CliCommand::Ctl {
        command: ControlCommand::RegisterExternalAppSession {
            title,
            bundle_id: validated.bundle_id,
            app_name: validated.app_name,
            pid: validated.pid,
            surface: validated.surface,
            folder,
            adopt_session_id,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl session release-app --id <session_id>`.
fn parse_ctl_session_release_app(
    cursor: std::vec::IntoIter<String>,
    socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let Some((session_id, socket_path)) =
        parse_ctl_session_required_id("owo-mux ctl session release-app", cursor, socket_path)?
    else {
        return Ok(CliCommand::Help);
    };
    Ok(CliCommand::Ctl {
        command: ControlCommand::ReleaseExternalAppSession { session_id },
        socket_path,
    })
}

/// Parses `owo-mux ctl session set-status --id <session_id> --status <running|needs_attention|error|stopped> [--subtitle <text>]`.
fn parse_ctl_session_set_status(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut session_id: Option<SessionId> = None;
    let mut status: Option<SessionStatus> = None;
    let mut subtitle: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--id", &mut cursor)? {
            reject_duplicate_option(&session_id, "--id")?;
            session_id = Some(parse_cli_session_id("--id", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--status", &mut cursor)? {
            reject_duplicate_option(&status, "--status")?;
            status = Some(
                parse_session_status(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--status",
                    message: err.to_string(),
                })?,
            );
            continue;
        }
        if let Some(value) = take_raw_option(&arg, "--subtitle", &mut cursor)? {
            reject_duplicate_option(&subtitle, "--subtitle")?;
            let validated =
                validate_external_app_subtitle(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--subtitle",
                    message: err.to_string(),
                })?;
            subtitle = Some(validated.unwrap_or_default());
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl session set-status",
            argument: arg,
        });
    }

    let session_id = session_id.ok_or(CliError::MissingValue("--id"))?;
    let status = status.ok_or(CliError::MissingValue("--status"))?;

    Ok(CliCommand::Ctl {
        command: ControlCommand::SetSessionStatus {
            session_id,
            status,
            subtitle,
        },
        socket_path,
    })
}

/// Parses `--id <session_id>` shared by `stage-rect` and `watch-stage` subcommands.
fn parse_ctl_session_required_id(
    command_name: &'static str,
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<Option<(SessionId, Option<PathBuf>)>, CliError> {
    let mut session_id: Option<SessionId> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(None);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--id", &mut cursor)? {
            reject_duplicate_option(&session_id, "--id")?;
            session_id = Some(parse_cli_session_id("--id", &value)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: command_name,
            argument: arg,
        });
    }

    let session_id = session_id.ok_or(CliError::MissingValue("--id"))?;
    Ok(Some((session_id, socket_path)))
}

/// Parses `owo-mux ctl session stage-rect --id <session_id>`.
fn parse_ctl_session_stage_rect(
    cursor: std::vec::IntoIter<String>,
    socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let Some((session_id, socket_path)) =
        parse_ctl_session_required_id("owo-mux ctl session stage-rect", cursor, socket_path)?
    else {
        return Ok(CliCommand::Help);
    };
    Ok(CliCommand::Ctl {
        command: ControlCommand::GetSessionStageRect { session_id },
        socket_path,
    })
}

/// Parses `owo-mux ctl session watch-stage --id <session_id>`.
fn parse_ctl_session_watch_stage(
    cursor: std::vec::IntoIter<String>,
    socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let Some((session_id, socket_path)) =
        parse_ctl_session_required_id("owo-mux ctl session watch-stage", cursor, socket_path)?
    else {
        return Ok(CliCommand::Help);
    };
    Ok(CliCommand::WatchStage {
        session_id,
        socket_path,
    })
}

/// Parses `owo-mux ctl sessions list [--host <id>] [--status <status>]`.
fn parse_ctl_sessions_list(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut host_id: Option<HostId> = None;
    let mut status: Option<SessionStatus> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--host", &mut cursor)? {
            reject_duplicate_option(&host_id, "--host")?;
            host_id = Some(HostId::new(value));
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--status", &mut cursor)? {
            reject_duplicate_option(&status, "--status")?;
            status = Some(
                parse_session_status(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--status",
                    message: err.to_string(),
                })?,
            );
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl sessions list",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ListSessions { host_id, status },
        socket_path,
    })
}

/// Parses `owo-mux ctl sessions focus (<id> | --index <1..N>) [--no-activate]`.
fn parse_ctl_sessions_focus(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut session_id: Option<SessionId> = None;
    let mut index: Option<usize> = None;
    let mut activate = true;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--no-activate" {
            activate = false;
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--index", &mut cursor)? {
            reject_duplicate_option(&index, "--index")?;
            index = Some(
                parse_one_based_index_str("focus_session", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--index",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl sessions focus",
                argument: arg,
            });
        }
        if session_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl sessions focus",
                argument: arg,
            });
        }
        session_id = Some(parse_cli_session_id("<id>", &arg)?);
    }

    let target = match (session_id, index) {
        (Some(id), None) => FocusTarget::SessionId(id),
        (None, Some(idx)) => FocusTarget::Index(idx),
        (Some(_), Some(_)) => {
            return Err(CliError::InvalidValue {
                flag: "sessions focus",
                message: "specify either `<id>` or `--index <1..N>`, not both".into(),
            });
        }
        (None, None) => {
            return Err(CliError::InvalidValue {
                flag: "sessions focus",
                message: "specify either `<id>` or `--index <1..N>`".into(),
            });
        }
    };

    Ok(CliCommand::Ctl {
        command: ControlCommand::FocusSession { target, activate },
        socket_path,
    })
}

/// Parses `owo-mux ctl sessions cycle (next | prev) [--no-activate]`.
fn parse_ctl_sessions_cycle(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut direction: Option<CycleDirection> = None;
    let mut activate = true;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--no-activate" {
            activate = false;
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl sessions cycle",
                argument: arg,
            });
        }
        if direction.is_some() {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl sessions cycle",
                argument: arg,
            });
        }
        direction = Some(
            CycleDirection::parse(&arg).map_err(|err| CliError::InvalidValue {
                flag: "direction",
                message: err.to_string(),
            })?,
        );
    }

    let Some(direction) = direction else {
        return Err(CliError::InvalidValue {
            flag: "direction",
            message: "expected `next` or `prev`".into(),
        });
    };

    Ok(CliCommand::Ctl {
        command: ControlCommand::CycleSession {
            direction,
            activate,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl sessions next-attention [--no-activate]`.
fn parse_ctl_sessions_next_attention(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut activate = true;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--no-activate" {
            activate = false;
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl sessions next-attention",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::FocusNextAttention { activate },
        socket_path,
    })
}

/// Parses `owo-mux ctl sessions create [--host <id>] [--title <t>] [--cwd <dir>] [--program <p>] [--arg <a>]... [--no-activate]`.
fn parse_ctl_sessions_create(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut host_id: Option<HostId> = None;
    let mut title: Option<String> = None;
    let mut working_directory: Option<String> = None;
    let mut program: Option<String> = None;
    let mut args: Vec<String> = Vec::new();
    let mut activate = true;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--no-activate" {
            activate = false;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--host", &mut cursor)? {
            reject_duplicate_option(&host_id, "--host")?;
            host_id = Some(HostId::new(value));
            continue;
        }
        if let Some(value) = take_non_empty_title_option(&arg, &mut cursor)? {
            reject_duplicate_option(&title, "--title")?;
            title = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--cwd", &mut cursor)? {
            reject_duplicate_option(&working_directory, "--cwd")?;
            working_directory = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--program", &mut cursor)? {
            reject_duplicate_option(&program, "--program")?;
            program = Some(value);
            continue;
        }
        if let Some(value) = take_raw_option(&arg, "--arg", &mut cursor)? {
            args.push(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl sessions create",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::CreateSession {
            host_id,
            title,
            working_directory,
            program,
            args,
            activate,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl sessions close [<id>]`.
fn parse_ctl_sessions_close(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut session_id: Option<SessionId> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl sessions close",
                argument: arg,
            });
        }
        if session_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl sessions close",
                argument: arg,
            });
        }
        session_id = Some(parse_cli_session_id("<id>", &arg)?);
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::CloseSession { session_id },
        socket_path,
    })
}

/// Parses `owo-mux ctl send [--session <id>] [--text <str>] [--paste] [--enter] [--key <name>]...`.
fn parse_ctl_send_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut session_id: Option<SessionId> = None;
    let mut text: Option<String> = None;
    let mut keys: Vec<String> = Vec::new();
    let mut enter = false;
    let mut bracketed_paste = false;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--paste" {
            bracketed_paste = true;
            continue;
        }
        if arg == "--enter" {
            enter = true;
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--session", &mut cursor)? {
            reject_duplicate_option(&session_id, "--session")?;
            session_id = Some(parse_cli_session_id("--session", &value)?);
            continue;
        }
        if let Some(value) = take_raw_option(&arg, "--text", &mut cursor)? {
            reject_duplicate_option(&text, "--text")?;
            if value.len() > MAX_SEND_KEYS_BYTES {
                return Err(CliError::InvalidValue {
                    flag: "--text",
                    message: format!(
                        "`--text` exceeds maximum {MAX_SEND_KEYS_BYTES} bytes ({})",
                        value.len()
                    ),
                });
            }
            text = Some(value);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--key", &mut cursor)? {
            parse_terminal_key_name(&value).map_err(|err| CliError::InvalidValue {
                flag: "--key",
                message: err.to_string(),
            })?;
            keys.push(value.trim().to_ascii_lowercase());
            if keys.len() > MAX_SEND_KEY_EVENTS {
                return Err(CliError::InvalidValue {
                    flag: "--key",
                    message: format!("`--key` exceeds maximum {MAX_SEND_KEY_EVENTS} events"),
                });
            }
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl send",
            argument: arg,
        });
    }

    let text = text.unwrap_or_default();
    if text.is_empty() && keys.is_empty() && !enter {
        return Err(CliError::InvalidValue {
            flag: "send",
            message: "specify at least one of `--text`, `--key`, or `--enter`".into(),
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::SendKeys {
            session_id,
            text,
            keys,
            enter,
            bracketed_paste,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl read [--session <id>]`.
fn parse_ctl_read_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut session_id: Option<SessionId> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--session", &mut cursor)? {
            reject_duplicate_option(&session_id, "--session")?;
            session_id = Some(parse_cli_session_id("--session", &value)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl read",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ReadTerminal { session_id },
        socket_path,
    })
}

/// Result of scanning a single required positional argument for a leaf `ctl` subcommand (`RULE-027`).
enum SinglePositionalScan {
    /// Caller passed `-h` or `--help`, so CLI parsing should print usage and exit.
    Help,
    /// Non-empty trimmed positional value parsed after any `--socket` options.
    Value(String),
}

/// Consumes `--help`, `--socket`, and a single required positional argument for leaf `ctl` subcommands (`RULE-027`).
fn parse_single_positional_arg(
    command_name: &'static str,
    arg_label: &'static str,
    cursor: &mut std::vec::IntoIter<String>,
    socket_path: &mut Option<PathBuf>,
) -> Result<SinglePositionalScan, CliError> {
    let mut value: Option<String> = None;
    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(SinglePositionalScan::Help);
        }
        if try_consume_socket_flag(&arg, cursor, socket_path, true)? {
            continue;
        }
        if arg.starts_with('-') || value.is_some() {
            return Err(CliError::UnknownArgument {
                command: command_name,
                argument: arg,
            });
        }
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidValue {
                flag: arg_label,
                message: format!("`{arg_label}` cannot be empty"),
            });
        }
        value = Some(trimmed.to_string());
    }
    match value {
        Some(val) => Ok(SinglePositionalScan::Value(val)),
        None => Err(CliError::MissingValue(arg_label)),
    }
}

/// Parses a strict boolean CLI option value (`true` or `false`).
fn parse_cli_bool(flag: &'static str, raw: &str) -> Result<bool, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(CliError::InvalidValue {
            flag,
            message: format!("expected `true` or `false`, got `{raw}`"),
        }),
    }
}

/// Consumes `--title <value>` (accepting values beginning with `-`) and validates it is non-blank (`RULE-027`).
fn take_non_empty_title_option(
    arg: &str,
    cursor: &mut std::vec::IntoIter<String>,
) -> Result<Option<String>, CliError> {
    let Some(value) = take_raw_option(arg, "--title", cursor)? else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CliError::InvalidValue {
            flag: "--title",
            message: "title cannot be empty".into(),
        });
    }
    Ok(Some(trimmed.to_string()))
}

/// Validates a configured `[agents.*]` profile ID or executable command for CLI flags and positionals (`RULE-027`).
fn validate_cli_agent_command(flag: &'static str, raw: &str) -> Result<(), CliError> {
    if !is_valid_agent_command(raw) {
        return Err(CliError::InvalidValue {
            flag,
            message: format!(
                "invalid agent command `{raw}` (must be a single command without whitespace or control chars)"
            ),
        });
    }
    Ok(())
}

/// Parses `owo-mux ctl panels <list|toggle|set-layout|reset-layout> ...`.
fn parse_ctl_panels_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl panels", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "list" => parse_ctl_no_arg_command(
            "owo-mux ctl panels list",
            ControlCommand::ListPanels,
            cursor,
            socket_path,
        ),
        "toggle" => parse_ctl_panels_toggle(cursor, socket_path),
        "set-layout" => parse_ctl_panels_set_layout(cursor, socket_path),
        "reset-layout" => parse_ctl_no_arg_command(
            "owo-mux ctl panels reset-layout",
            ControlCommand::ResetLayout,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl panels",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl panels toggle <slot>`.
fn parse_ctl_panels_toggle(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let raw_slot = match parse_single_positional_arg(
        "owo-mux ctl panels toggle",
        "<slot>",
        &mut cursor,
        &mut socket_path,
    )? {
        SinglePositionalScan::Help => return Ok(CliCommand::Help),
        SinglePositionalScan::Value(val) => val,
    };
    let slot =
        parse_panel_slot("toggle_panel", &raw_slot).map_err(|err| CliError::InvalidValue {
            flag: "<slot>",
            message: err.to_string(),
        })?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::TogglePanel { slot },
        socket_path,
    })
}

/// Parses `owo-mux ctl panels set-layout [--preset <name>] [--sidebar <bool>] [--buddies <bool>] [--tickets <bool>] [--artifact <bool>]`.
fn parse_ctl_panels_set_layout(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut preset: Option<LayoutPreset> = None;
    let mut sidebar: Option<bool> = None;
    let mut buddies_sliver: Option<bool> = None;
    let mut tickets: Option<bool> = None;
    let mut artifact: Option<bool> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--preset", &mut cursor)? {
            reject_duplicate_option(&preset, "--preset")?;
            preset = Some(
                LayoutPreset::parse(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--preset",
                    message: err.to_string(),
                })?,
            );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--sidebar", &mut cursor)? {
            reject_duplicate_option(&sidebar, "--sidebar")?;
            sidebar = Some(parse_cli_bool("--sidebar", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--buddies", &mut cursor)? {
            reject_duplicate_option(&buddies_sliver, "--buddies")?;
            buddies_sliver = Some(parse_cli_bool("--buddies", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--tickets", &mut cursor)? {
            reject_duplicate_option(&tickets, "--tickets")?;
            tickets = Some(parse_cli_bool("--tickets", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--artifact", &mut cursor)? {
            reject_duplicate_option(&artifact, "--artifact")?;
            artifact = Some(parse_cli_bool("--artifact", &value)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl panels set-layout",
            argument: arg,
        });
    }

    if preset.is_none()
        && sidebar.is_none()
        && buddies_sliver.is_none()
        && tickets.is_none()
        && artifact.is_none()
    {
        return Err(CliError::InvalidValue {
            flag: "set-layout",
            message:
                "specify at least one of `--preset`, `--sidebar`, `--buddies`, `--tickets`, or `--artifact`"
                    .into(),
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::SetLayout {
            preset,
            sidebar,
            buddies_sliver,
            tickets,
            artifact,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl theme set <preset|custom_palette_id>`.
fn parse_ctl_theme_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action = match consume_subcommand_token("owo-mux ctl theme", &mut cursor, &mut socket_path)?
    {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };
    if action != "set" {
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl theme",
            argument: action,
        });
    }
    let raw_name = match parse_single_positional_arg(
        "owo-mux ctl theme set",
        "<name>",
        &mut cursor,
        &mut socket_path,
    )? {
        SinglePositionalScan::Help => return Ok(CliCommand::Help),
        SinglePositionalScan::Value(val) => val,
    };
    let (preset, custom_palette_id) = parse_theme_or_custom_palette_arg("set_theme", &raw_name)
        .map_err(|err| CliError::InvalidValue {
            flag: "<name>",
            message: err.to_string(),
        })?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::SetTheme {
            preset,
            custom_palette_id,
            overrides: ThemeOverrides::default(),
        },
        socket_path,
    })
}

/// Reads a bounded UTF-8 JSON file from `raw_path`, rejecting oversized payloads before parsing (`RULE-025`).
fn read_bounded_json_file(raw_path: &str, max_bytes: usize) -> Result<JsonValue, CliError> {
    let expanded = expand_tilde_path(raw_path).map_err(|err| CliError::InvalidValue {
        flag: "--file",
        message: err.to_string(),
    })?;
    let file = fs::File::open(&expanded).map_err(|err| CliError::InvalidValue {
        flag: "--file",
        message: format!("failed to open `{}`: {err}", expanded.display()),
    })?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| CliError::InvalidValue {
            flag: "--file",
            message: format!("failed to read `{}`: {err}", expanded.display()),
        })?;
    if bytes.len() > max_bytes {
        return Err(CliError::InvalidValue {
            flag: "--file",
            message: format!(
                "JSON file `{}` exceeds maximum size of {max_bytes} bytes",
                expanded.display()
            ),
        });
    }
    let text = String::from_utf8(bytes).map_err(|err| CliError::InvalidValue {
        flag: "--file",
        message: format!(
            "JSON file `{}` is not valid UTF-8: {err}",
            expanded.display()
        ),
    })?;
    parse_json(&text).map_err(|err| CliError::InvalidValue {
        flag: "--file",
        message: format!("invalid JSON in `{}`: {err}", expanded.display()),
    })
}

/// Parses an inline `--json <payload>` string with a strict byte ceiling (`RULE-025`).
fn parse_bounded_inline_json(raw_json: &str, max_bytes: usize) -> Result<JsonValue, CliError> {
    if raw_json.len() > max_bytes {
        return Err(CliError::InvalidValue {
            flag: "--json",
            message: format!("JSON payload exceeds maximum size of {max_bytes} bytes"),
        });
    }
    parse_json(raw_json).map_err(|err| CliError::InvalidValue {
        flag: "--json",
        message: format!("invalid JSON: {err}"),
    })
}

/// Parses `owo-mux ctl palettes (list | create ... | delete <id>)`.
fn parse_ctl_palettes_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl palettes", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "list" => parse_ctl_no_arg_command(
            "owo-mux ctl palettes list",
            ControlCommand::ListPalettes,
            cursor,
            socket_path,
        ),
        "create" => parse_ctl_palettes_create(cursor, socket_path),
        "delete" => {
            let raw_id = match parse_single_positional_arg(
                "owo-mux ctl palettes delete",
                "<id>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            let id = validate_custom_palette_id(&raw_id).map_err(|err| CliError::InvalidValue {
                flag: "<id>",
                message: err.to_string(),
            })?;
            Ok(CliCommand::Ctl {
                command: ControlCommand::DeletePalette { id },
                socket_path,
            })
        }
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl palettes",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl palettes create (--file <path> | --json <json> | --id <id> [--label <l>] [--base <preset>] [--color <token=#RRGGBB>]...) [--activate]`.
fn parse_ctl_palettes_create(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut file_path: Option<String> = None;
    let mut inline_json: Option<String> = None;
    let mut id: Option<String> = None;
    let mut label: Option<String> = None;
    let mut base_preset: Option<String> = None;
    let mut colors: BTreeMap<String, JsonValue> = BTreeMap::new();
    let mut activate_flag = false;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--activate" {
            activate_flag = true;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--file", &mut cursor)? {
            reject_duplicate_option(&file_path, "--file")?;
            file_path = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--json", &mut cursor)? {
            reject_duplicate_option(&inline_json, "--json")?;
            inline_json = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--id", &mut cursor)? {
            reject_duplicate_option(&id, "--id")?;
            id = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--label", &mut cursor)? {
            reject_duplicate_option(&label, "--label")?;
            label = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--base", &mut cursor)? {
            reject_duplicate_option(&base_preset, "--base")?;
            base_preset = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--color", &mut cursor)? {
            let Some((raw_token, raw_hex)) = value.split_once('=') else {
                return Err(CliError::InvalidValue {
                    flag: "--color",
                    message: format!("expected `<token>=<#RRGGBB>`, got `{value}`"),
                });
            };
            let token = raw_token.trim();
            let hex = raw_hex.trim();
            if token.is_empty() || hex.is_empty() {
                return Err(CliError::InvalidValue {
                    flag: "--color",
                    message: format!("expected `<token>=<#RRGGBB>`, got `{value}`"),
                });
            }
            colors.insert(token.to_string(), JsonValue::String(hex.to_string()));
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl palettes create",
            argument: arg,
        });
    }

    if file_path.is_some() && inline_json.is_some() {
        return Err(CliError::InvalidValue {
            flag: "--file",
            message: "specify at most one of `--file` or `--json`".into(),
        });
    }

    let has_field_flags =
        id.is_some() || label.is_some() || base_preset.is_some() || !colors.is_empty();
    let mut json_value = if let Some(path) = file_path {
        if has_field_flags {
            return Err(CliError::InvalidValue {
                flag: "--file",
                message: "cannot combine `--file` with `--id`, `--label`, `--base`, or `--color`"
                    .into(),
            });
        }
        read_bounded_json_file(&path, MAX_CONTROL_MESSAGE_BYTES)?
    } else if let Some(raw_json) = inline_json {
        if has_field_flags {
            return Err(CliError::InvalidValue {
                flag: "--json",
                message: "cannot combine `--json` with `--id`, `--label`, `--base`, or `--color`"
                    .into(),
            });
        }
        parse_bounded_inline_json(&raw_json, MAX_CONTROL_MESSAGE_BYTES)?
    } else {
        let palette_id = id.ok_or(CliError::MissingValue("--id"))?;
        let mut object = BTreeMap::new();
        object.insert("id".into(), JsonValue::String(palette_id));
        if let Some(palette_label) = label {
            object.insert("label".into(), JsonValue::String(palette_label));
        }
        if let Some(base) = base_preset {
            object.insert("base_preset".into(), JsonValue::String(base));
        }
        if !colors.is_empty() {
            object.insert("colors".into(), JsonValue::Object(colors));
        }
        JsonValue::Object(object)
    };

    let JsonValue::Object(ref mut obj) = json_value else {
        return Err(CliError::InvalidValue {
            flag: "palettes create",
            message: "palette payload must be a JSON object".into(),
        });
    };
    if activate_flag {
        obj.insert("activate".into(), JsonValue::Bool(true));
    }

    let command = ControlCommand::from_tool_call("create_palette", &json_value).map_err(|err| {
        CliError::InvalidValue {
            flag: "palettes create",
            message: err.to_string(),
        }
    })?;
    Ok(CliCommand::Ctl {
        command,
        socket_path,
    })
}

/// Parses `owo-mux ctl ambients (list | create ... | delete <id>)`.
fn parse_ctl_ambients_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl ambients", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "list" => parse_ctl_no_arg_command(
            "owo-mux ctl ambients list",
            ControlCommand::ListAmbients,
            cursor,
            socket_path,
        ),
        "create" => parse_ctl_ambients_create(cursor, socket_path),
        "delete" => {
            let raw_id = match parse_single_positional_arg(
                "owo-mux ctl ambients delete",
                "<id>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            let id = validate_custom_ambient_id(&raw_id).map_err(|err| CliError::InvalidValue {
                flag: "<id>",
                message: err.to_string(),
            })?;
            Ok(CliCommand::Ctl {
                command: ControlCommand::DeleteAmbient { id },
                socket_path,
            })
        }
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl ambients",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl ambients create (--file <path> | --json <json>) [--activate]`.
fn parse_ctl_ambients_create(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut file_path: Option<String> = None;
    let mut inline_json: Option<String> = None;
    let mut activate_flag = false;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--activate" {
            activate_flag = true;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--file", &mut cursor)? {
            reject_duplicate_option(&file_path, "--file")?;
            file_path = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--json", &mut cursor)? {
            reject_duplicate_option(&inline_json, "--json")?;
            inline_json = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl ambients create",
            argument: arg,
        });
    }

    let mut json_value = match (file_path, inline_json) {
        (Some(_), Some(_)) => {
            return Err(CliError::InvalidValue {
                flag: "--file",
                message: "specify exactly one of `--file` or `--json`".into(),
            });
        }
        (Some(path), None) => read_bounded_json_file(&path, MAX_CONTROL_MESSAGE_BYTES)?,
        (None, Some(raw_json)) => parse_bounded_inline_json(&raw_json, MAX_CONTROL_MESSAGE_BYTES)?,
        (None, None) => {
            return Err(CliError::InvalidValue {
                flag: "ambients create",
                message: "specify `--file <json_path>` or `--json <json>`".into(),
            });
        }
    };

    let JsonValue::Object(ref mut obj) = json_value else {
        return Err(CliError::InvalidValue {
            flag: "ambients create",
            message: "ambient payload must be a JSON object".into(),
        });
    };
    if activate_flag {
        obj.insert("activate".into(), JsonValue::Bool(true));
    }

    let command = ControlCommand::from_tool_call("create_ambient", &json_value).map_err(|err| {
        CliError::InvalidValue {
            flag: "ambients create",
            message: err.to_string(),
        }
    })?;
    Ok(CliCommand::Ctl {
        command,
        socket_path,
    })
}

/// Parses `owo-mux ctl buddies (list | create ... | delete <id> | use <id> ...)`.
fn parse_ctl_buddies_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl buddies", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "list" => parse_ctl_no_arg_command(
            "owo-mux ctl buddies list",
            ControlCommand::ListBuddySprites,
            cursor,
            socket_path,
        ),
        "create" => parse_ctl_buddies_create(cursor, socket_path),
        "delete" => {
            let raw_id = match parse_single_positional_arg(
                "owo-mux ctl buddies delete",
                "<id>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            let id = validate_asset_id(&raw_id).map_err(|err| CliError::InvalidValue {
                flag: "<id>",
                message: err.to_string(),
            })?;
            Ok(CliCommand::Ctl {
                command: ControlCommand::DeleteBuddySprite { id },
                socket_path,
            })
        }
        "use" => parse_ctl_buddies_use(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl buddies",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl buddies create (--file <path> | --json <json>) [--session <id> | --apply-to-all]`.
fn parse_ctl_buddies_create(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut file_path: Option<String> = None;
    let mut inline_json: Option<String> = None;
    let mut session_id: Option<SessionId> = None;
    let mut apply_to_all = false;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--apply-to-all" || arg == "--all" {
            apply_to_all = true;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--file", &mut cursor)? {
            reject_duplicate_option(&file_path, "--file")?;
            file_path = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--json", &mut cursor)? {
            reject_duplicate_option(&inline_json, "--json")?;
            inline_json = Some(value);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--session", &mut cursor)? {
            reject_duplicate_option(&session_id, "--session")?;
            session_id = Some(parse_cli_session_id("--session", &value)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl buddies create",
            argument: arg,
        });
    }

    let mut json_value = match (file_path, inline_json) {
        (Some(_), Some(_)) => {
            return Err(CliError::InvalidValue {
                flag: "--file",
                message: "specify exactly one of `--file` or `--json`".into(),
            });
        }
        (Some(path), None) => read_bounded_json_file(&path, MAX_CONTROL_MESSAGE_BYTES)?,
        (None, Some(raw_json)) => parse_bounded_inline_json(&raw_json, MAX_CONTROL_MESSAGE_BYTES)?,
        (None, None) => {
            return Err(CliError::InvalidValue {
                flag: "buddies create",
                message: "specify `--file <json_path>` or `--json <json>`".into(),
            });
        }
    };

    let JsonValue::Object(ref mut obj) = json_value else {
        return Err(CliError::InvalidValue {
            flag: "buddies create",
            message: "buddy sprite payload must be a JSON object".into(),
        });
    };
    if let Some(target_session) = session_id {
        obj.insert("session_id".into(), session_id_to_json(target_session));
    }
    if apply_to_all {
        obj.insert("apply_to_all".into(), JsonValue::Bool(true));
    }

    let command =
        ControlCommand::from_tool_call("create_buddy_sprite", &json_value).map_err(|err| {
            CliError::InvalidValue {
                flag: "buddies create",
                message: err.to_string(),
            }
        })?;
    Ok(CliCommand::Ctl {
        command,
        socket_path,
    })
}

/// Parses `owo-mux ctl buddies use <id> (--session <id> | --all)`.
fn parse_ctl_buddies_use(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut buddy_id: Option<String> = None;
    let mut session_id: Option<SessionId> = None;
    let mut apply_to_all = false;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--all" || arg == "--apply-to-all" {
            apply_to_all = true;
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--session", &mut cursor)? {
            reject_duplicate_option(&session_id, "--session")?;
            session_id = Some(parse_cli_session_id("--session", &value)?);
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl buddies use",
                argument: arg,
            });
        }
        if buddy_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl buddies use",
                argument: arg,
            });
        }
        buddy_id = Some(arg);
    }

    let raw_id = buddy_id.ok_or(CliError::MissingValue("<id>"))?;
    let id = validate_asset_id(&raw_id).map_err(|err| CliError::InvalidValue {
        flag: "<id>",
        message: err.to_string(),
    })?;

    match (session_id, apply_to_all) {
        (Some(_), true) => Err(CliError::InvalidValue {
            flag: "--all",
            message: "cannot combine `--session` and `--all`".into(),
        }),
        (None, false) => Err(CliError::InvalidValue {
            flag: "buddies use",
            message: "specify either `--session <id>` or `--all`".into(),
        }),
        (Some(target_session), false) => Ok(CliCommand::Ctl {
            command: ControlCommand::SetBuddySprite {
                session_id: target_session,
                sprite: BuddySpriteCommand::CustomBuddy { id },
            },
            socket_path,
        }),
        (None, true) => Ok(CliCommand::Ctl {
            command: ControlCommand::UpdateSettings {
                theme_preset: None,
                custom_palette_id: None,
                attention_color: None,
                icon_pack: None,
                custom_buddy_id: Some(Some(id)),
                apply_to_all: true,
                show_inline_buddies: None,
                default_sidebar_mode: None,
                terminal_font_size_px: None,
                ambient_visible: None,
                ambient_preset: None,
                custom_ambient_id: None,
                dangerously_skip_permissions: None,
                confirm_close_session: None,
                keep_alive_enabled: None,
                debug_mode: None,
                notifications: NotificationSettingsUpdate::default(),
                status_bar: StatusBarSettingsUpdate::default(),
                terminal: Box::default(),
                reset_terminal_defaults: false,
                speak_tab_mode: None,
                control_tile_hidden: None,
                local_buddy_pack: None,
            },
            socket_path,
        }),
    }
}

/// Parses `owo-mux ctl keep-alive <status|toggle|popover> ...`.
fn parse_ctl_keep_alive_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl keep-alive", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "status" => parse_ctl_no_arg_command(
            "owo-mux ctl keep-alive status",
            ControlCommand::GetKeepAliveStatus,
            cursor,
            socket_path,
        ),
        "toggle" => parse_ctl_no_arg_command(
            "owo-mux ctl keep-alive toggle",
            ControlCommand::ToggleKeepAlive,
            cursor,
            socket_path,
        ),
        "popover" => {
            let raw_action = match parse_single_positional_arg(
                "owo-mux ctl keep-alive popover",
                "<open|close|toggle>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            let parsed_action =
                PopoverAction::parse(&raw_action).map_err(|err| CliError::InvalidValue {
                    flag: "<open|close|toggle>",
                    message: err.to_string(),
                })?;
            Ok(CliCommand::Ctl {
                command: ControlCommand::SetKeepAlivePopover {
                    action: parsed_action,
                },
                socket_path,
            })
        }
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl keep-alive",
            argument: action,
        }),
    }
}

/// Returns `true` if `raw` begins with an `http://` or `https://` scheme prefix (case-insensitive).
fn starts_with_http_scheme(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Parses `owo-mux ctl artifact <open|reload|close> ...`.
fn parse_ctl_artifact_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl artifact", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "open" => parse_ctl_artifact_open(cursor, socket_path),
        "reload" => parse_ctl_artifact_reload(cursor, socket_path),
        "close" => parse_ctl_no_arg_command(
            "owo-mux ctl artifact close",
            ControlCommand::CloseArtifact,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl artifact",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl artifact open (--url <url> | --path <path>) [--title <t>]`.
fn parse_ctl_artifact_open(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut url: Option<String> = None;
    let mut path: Option<String> = None;
    let mut title: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--url", &mut cursor)? {
            reject_duplicate_option(&url, "--url")?;
            if !starts_with_http_scheme(&value) {
                return Err(CliError::InvalidValue {
                    flag: "--url",
                    message: "expected an http:// or https:// URL (use `--path` for local files)"
                        .into(),
                });
            }
            url = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--path", &mut cursor)? {
            reject_duplicate_option(&path, "--path")?;
            if starts_with_http_scheme(&value) {
                return Err(CliError::InvalidValue {
                    flag: "--path",
                    message: "expected a local filesystem path (use `--url` for http/https URLs)"
                        .into(),
                });
            }
            path = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_title_option(&arg, &mut cursor)? {
            reject_duplicate_option(&title, "--title")?;
            title = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl artifact open",
            argument: arg,
        });
    }

    let target = match (url, path) {
        (Some(u), None) => u,
        (None, Some(p)) => p,
        (Some(_), Some(_)) => {
            return Err(CliError::InvalidValue {
                flag: "artifact open",
                message: "specify either `--url <url>` or `--path <path>`, not both".into(),
            });
        }
        (None, None) => {
            return Err(CliError::InvalidValue {
                flag: "artifact open",
                message: "specify either `--url <url>` or `--path <path>`".into(),
            });
        }
    };

    Ok(CliCommand::Ctl {
        command: ControlCommand::OpenArtifact { target, title },
        socket_path,
    })
}

/// Parses `owo-mux ctl artifact reload [--panel <id>]`.
fn parse_ctl_artifact_reload(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut panel_id: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--panel", &mut cursor)? {
            reject_duplicate_option(&panel_id, "--panel")?;
            panel_id = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl artifact reload",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ReloadPanel { panel_id },
        socket_path,
    })
}

/// Parses `owo-mux ctl wasm register --id <id> [--title <t>] --path <path> [--no-open]`.
fn parse_ctl_wasm_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action = match consume_subcommand_token("owo-mux ctl wasm", &mut cursor, &mut socket_path)?
    {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };
    if action != "register" {
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl wasm",
            argument: action,
        });
    }

    let mut id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut path: Option<String> = None;
    let mut open = true;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--no-open" {
            open = false;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--id", &mut cursor)? {
            reject_duplicate_option(&id, "--id")?;
            validate_wasm_panel_id(&value).map_err(|err| CliError::InvalidValue {
                flag: "--id",
                message: err.to_string(),
            })?;
            id = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_title_option(&arg, &mut cursor)? {
            reject_duplicate_option(&title, "--title")?;
            title = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--path", &mut cursor)? {
            reject_duplicate_option(&path, "--path")?;
            path = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl wasm register",
            argument: arg,
        });
    }

    let Some(id) = id else {
        return Err(CliError::MissingValue("--id"));
    };
    let Some(path) = path else {
        return Err(CliError::MissingValue("--path"));
    };

    Ok(CliCommand::Ctl {
        command: ControlCommand::RegisterWasmPanel {
            id,
            path,
            title,
            open,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl tickets <list|filter|refresh|focus|dispatch|launcher> ...`.
fn parse_ctl_tickets_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl tickets", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "list" => parse_ctl_tickets_list(cursor, socket_path),
        "filter" => parse_ctl_tickets_filter(cursor, socket_path),
        "refresh" => parse_ctl_no_arg_command(
            "owo-mux ctl tickets refresh",
            ControlCommand::ReloadPanel {
                panel_id: Some("tickets".into()),
            },
            cursor,
            socket_path,
        ),
        "focus" => parse_ctl_tickets_focus(cursor, socket_path),
        "dispatch" => parse_ctl_tickets_dispatch(cursor, socket_path),
        "launcher" => parse_ctl_tickets_launcher(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl tickets",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl tickets list [--state <state>] [--repo <owner/repo>]`.
fn parse_ctl_tickets_list(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut state: Option<TicketState> = None;
    let mut repository: Option<RepoSlug> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--state", &mut cursor)? {
            reject_duplicate_option(&state, "--state")?;
            state = Some(
                parse_ticket_state(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--state",
                    message: err.to_string(),
                })?,
            );
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--repo", &mut cursor)? {
            reject_duplicate_option(&repository, "--repo")?;
            repository = Some(
                RepoSlug::parse(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--repo",
                    message: err.to_string(),
                })?,
            );
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl tickets list",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ListTickets { state, repository },
        socket_path,
    })
}

/// Parses `owo-mux ctl tickets filter (all|current-repo|frontier|active|blocked)`.
fn parse_ctl_tickets_filter(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let raw_filter = match parse_single_positional_arg(
        "owo-mux ctl tickets filter",
        "<filter>",
        &mut cursor,
        &mut socket_path,
    )? {
        SinglePositionalScan::Help => return Ok(CliCommand::Help),
        SinglePositionalScan::Value(val) => val,
    };
    let filter = parse_ticket_filter("set_ticket_filter", &raw_filter).map_err(|err| {
        CliError::InvalidValue {
            flag: "<filter>",
            message: err.to_string(),
        }
    })?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::SetTicketFilter { filter },
        socket_path,
    })
}

/// Parses `owo-mux ctl tickets focus <ticket_id> [--no-activate]`.
fn parse_ctl_tickets_focus(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut ticket_id: Option<TicketId> = None;
    let mut activate = true;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--no-activate" {
            activate = false;
            continue;
        }
        if arg.starts_with('-') || ticket_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl tickets focus",
                argument: arg,
            });
        }
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidValue {
                flag: "<ticket_id>",
                message: "ticket_id cannot be empty".into(),
            });
        }
        ticket_id = Some(TicketId::new(trimmed));
    }

    let Some(ticket_id) = ticket_id else {
        return Err(CliError::MissingValue("<ticket_id>"));
    };

    Ok(CliCommand::Ctl {
        command: ControlCommand::FocusTicket {
            ticket_id,
            activate,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl tickets dispatch <ticket_id> [--host <id>] [--agent <agent>]`.
fn parse_ctl_tickets_dispatch(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut ticket_id: Option<TicketId> = None;
    let mut host_id: Option<HostId> = None;
    let mut agent: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--host", &mut cursor)? {
            reject_duplicate_option(&host_id, "--host")?;
            host_id = Some(HostId::new(value));
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--agent", &mut cursor)? {
            reject_duplicate_option(&agent, "--agent")?;
            validate_cli_agent_command("--agent", &value)?;
            agent = Some(value);
            continue;
        }
        if arg.starts_with('-') || ticket_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl tickets dispatch",
                argument: arg,
            });
        }
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidValue {
                flag: "<ticket_id>",
                message: "ticket_id cannot be empty".into(),
            });
        }
        ticket_id = Some(TicketId::new(trimmed));
    }

    let Some(ticket_id) = ticket_id else {
        return Err(CliError::MissingValue("<ticket_id>"));
    };

    Ok(CliCommand::Ctl {
        command: ControlCommand::DispatchTicket {
            ticket_id,
            host_id,
            agent,
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl tickets launcher (open <ticket_id> | select-host <id> | select-agent <agent> | confirm | cancel)`.
fn parse_ctl_tickets_launcher(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action = match consume_subcommand_token(
        "owo-mux ctl tickets launcher",
        &mut cursor,
        &mut socket_path,
    )? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };

    match action.as_str() {
        "open" => {
            let raw_id = match parse_single_positional_arg(
                "owo-mux ctl tickets launcher open",
                "<ticket_id>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            Ok(CliCommand::Ctl {
                command: ControlCommand::OpenTicketLauncher {
                    ticket_id: TicketId::new(raw_id),
                },
                socket_path,
            })
        }
        "select-host" => {
            let raw_host = match parse_single_positional_arg(
                "owo-mux ctl tickets launcher select-host",
                "<host_id>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            Ok(CliCommand::Ctl {
                command: ControlCommand::SelectLauncherHost {
                    host_id: HostId::new(raw_host),
                },
                socket_path,
            })
        }
        "select-agent" => {
            let raw_agent = match parse_single_positional_arg(
                "owo-mux ctl tickets launcher select-agent",
                "<agent>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            validate_cli_agent_command("<agent>", &raw_agent)?;
            Ok(CliCommand::Ctl {
                command: ControlCommand::SelectLauncherAgent { agent: raw_agent },
                socket_path,
            })
        }
        "confirm" => parse_ctl_no_arg_command(
            "owo-mux ctl tickets launcher confirm",
            ControlCommand::ConfirmTicketLauncher,
            cursor,
            socket_path,
        ),
        "cancel" => parse_ctl_no_arg_command(
            "owo-mux ctl tickets launcher cancel",
            ControlCommand::CancelTicketLauncher,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl tickets launcher",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl settings <get|set|import-ghostty|terminal-themes> ...`.
fn parse_ctl_settings_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("owo-mux ctl settings", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "get" => parse_ctl_no_arg_command(
            "owo-mux ctl settings get",
            ControlCommand::GetSettings,
            cursor,
            socket_path,
        ),
        "set" | "update" => parse_ctl_settings_set(cursor, socket_path),
        "import-ghostty" | "import_ghostty" => {
            parse_ctl_settings_import_ghostty(cursor, socket_path)
        }
        "terminal-themes" | "terminal_themes" => parse_ctl_no_arg_command(
            "owo-mux ctl settings terminal-themes",
            ControlCommand::ListTerminalThemes,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl settings",
            argument: action,
        }),
    }
}

/// Parses `owo-mux ctl settings import-ghostty [--path <file>] [--dry-run]`.
fn parse_ctl_settings_import_ghostty(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut path: Option<String> = None;
    let mut dry_run = false;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--dry-run" {
            dry_run = true;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--path", &mut cursor)? {
            reject_duplicate_option(&path, "--path")?;
            if value.contains('\0') {
                return Err(CliError::InvalidValue {
                    flag: "--path",
                    message: "path cannot contain NUL bytes".into(),
                });
            }
            path = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl settings import-ghostty",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ImportGhosttyConfig {
            path,
            content: None,
            dry_run,
        },
        socket_path,
    })
}

/// Parses a CLI nullable `#RRGGBB` color flag (`#RRGGBB`, `RRGGBB`, or `default`/`none`/`null` to clear).
fn parse_cli_nullable_hex(flag: &'static str, raw: &str) -> Result<Option<u32>, CliError> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "default" | "none" | "null" | "clear") {
        return Ok(None);
    }
    parse_hex_rgb_color(trimmed)
        .map(Some)
        .ok_or_else(|| CliError::InvalidValue {
            flag,
            message: format!("expected #RRGGBB or default, got `{raw}`"),
        })
}

/// Parses a CLI nullable boolean flag (`true`/`false` or `default`/`none`/`null`/`vt` to clear).
fn parse_cli_nullable_bool(flag: &'static str, raw: &str) -> Result<Option<bool>, CliError> {
    let lower = raw.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "default" | "none" | "null" | "vt") {
        return Ok(None);
    }
    parse_cli_bool(flag, raw).map(Some)
}

/// Parses a CLI integer strictly bounded inside `[min, max]` without silent clamping.
fn parse_cli_bounded_u16(
    flag: &'static str,
    raw: &str,
    min: u16,
    max: u16,
) -> Result<u16, CliError> {
    let parsed = raw
        .trim()
        .parse::<u16>()
        .map_err(|_| CliError::InvalidValue {
            flag,
            message: format!("expected integer in {min}..={max}, got `{raw}`"),
        })?;
    if parsed < min || parsed > max {
        return Err(CliError::InvalidValue {
            flag,
            message: format!("expected integer in {min}..={max}, got `{parsed}`"),
        });
    }
    Ok(parsed)
}

/// Parses a CLI `u8` integer strictly bounded inside `[min, max]` without silent clamping.
fn parse_cli_bounded_u8(flag: &'static str, raw: &str, min: u8, max: u8) -> Result<u8, CliError> {
    let parsed = raw
        .trim()
        .parse::<u8>()
        .map_err(|_| CliError::InvalidValue {
            flag,
            message: format!("expected integer in {min}..={max}, got `{raw}`"),
        })?;
    if parsed < min || parsed > max {
        return Err(CliError::InvalidValue {
            flag,
            message: format!("expected integer in {min}..={max}, got `{parsed}`"),
        });
    }
    Ok(parsed)
}

/// Parses a CLI contrast ratio in `1.0..=21.0` and converts it to tenths (`10..=210`).
fn parse_cli_min_contrast_tenths(flag: &'static str, raw: &str) -> Result<u16, CliError> {
    let min_ratio = f64::from(MIN_MINIMUM_CONTRAST_TENTHS) / 10.0;
    let max_ratio = f64::from(MAX_MINIMUM_CONTRAST_TENTHS) / 10.0;
    let parsed = raw
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| CliError::InvalidValue {
            flag,
            message: format!(
                "expected contrast ratio in {min_ratio:.1}..={max_ratio:.1}, got `{raw}`"
            ),
        })?;
    if parsed < min_ratio || parsed > max_ratio {
        return Err(CliError::InvalidValue {
            flag,
            message: format!(
                "expected contrast ratio in {min_ratio:.1}..={max_ratio:.1}, got `{parsed}`"
            ),
        });
    }
    let tenths = (parsed * 10.0).round() as u16;
    Ok(tenths.clamp(MIN_MINIMUM_CONTRAST_TENTHS, MAX_MINIMUM_CONTRAST_TENTHS))
}

/// Merges a parsed `--terminal-json` patch into flag-populated `target`, rejecting duplicate fields fail-closed.
fn merge_terminal_json_update(
    target: &mut TerminalSettingsUpdate,
    json_update: TerminalSettingsUpdate,
    flat_font_size: Option<u8>,
) -> Result<(), CliError> {
    fn merge_opt<T>(dst: &mut Option<T>, src: Option<T>, field: &str) -> Result<(), CliError> {
        if let Some(val) = src {
            if dst.is_some() {
                return Err(CliError::InvalidValue {
                    flag: "--terminal-json",
                    message: format!(
                        "cannot specify `{field}` in both `--terminal-json` and an explicit CLI flag"
                    ),
                });
            }
            *dst = Some(val);
        }
        Ok(())
    }

    if flat_font_size.is_some() && json_update.font_size_px.is_some() {
        return Err(CliError::InvalidValue {
            flag: "--terminal-json",
            message:
                "cannot specify both `--terminal-font-size` and `--terminal-json` `font_size_px`"
                    .into(),
        });
    }

    merge_opt(
        &mut target.font_family,
        json_update.font_family,
        "font_family",
    )?;
    merge_opt(
        &mut target.font_size_px,
        json_update.font_size_px,
        "font_size_px",
    )?;
    merge_opt(
        &mut target.line_height_percent,
        json_update.line_height_percent,
        "line_height_percent",
    )?;
    merge_opt(
        &mut target.font_ligatures,
        json_update.font_ligatures,
        "font_ligatures",
    )?;
    merge_opt(
        &mut target.font_features,
        json_update.font_features,
        "font_features",
    )?;
    merge_opt(
        &mut target.ansi_palette_preset,
        json_update.ansi_palette_preset,
        "ansi_palette_preset",
    )?;
    if json_update.clear_ansi_palette_overrides {
        target.clear_ansi_palette_overrides = true;
    }
    for (idx, slot) in json_update.ansi_palette_overrides.into_iter().enumerate() {
        if let Some(val) = slot {
            target.ansi_palette_overrides[idx] = Some(val);
        }
    }
    merge_opt(
        &mut target.background_color,
        json_update.background_color,
        "background_color",
    )?;
    merge_opt(
        &mut target.foreground_color,
        json_update.foreground_color,
        "foreground_color",
    )?;
    merge_opt(
        &mut target.selection_background,
        json_update.selection_background,
        "selection_background",
    )?;
    merge_opt(
        &mut target.selection_foreground,
        json_update.selection_foreground,
        "selection_foreground",
    )?;
    merge_opt(
        &mut target.bold_is_bright,
        json_update.bold_is_bright,
        "bold_is_bright",
    )?;
    merge_opt(
        &mut target.minimum_contrast_tenths,
        json_update.minimum_contrast_tenths,
        "minimum_contrast_tenths",
    )?;
    merge_opt(
        &mut target.cursor_style,
        json_update.cursor_style,
        "cursor_style",
    )?;
    merge_opt(
        &mut target.cursor_blink,
        json_update.cursor_blink,
        "cursor_blink",
    )?;
    merge_opt(
        &mut target.cursor_opacity_percent,
        json_update.cursor_opacity_percent,
        "cursor_opacity_percent",
    )?;
    merge_opt(
        &mut target.cursor_color,
        json_update.cursor_color,
        "cursor_color",
    )?;
    merge_opt(
        &mut target.cursor_text_color,
        json_update.cursor_text_color,
        "cursor_text_color",
    )?;
    merge_opt(
        &mut target.padding_x_px,
        json_update.padding_x_px,
        "padding_x_px",
    )?;
    merge_opt(
        &mut target.padding_y_px,
        json_update.padding_y_px,
        "padding_y_px",
    )?;
    merge_opt(
        &mut target.scrollback_limit_bytes,
        json_update.scrollback_limit_bytes,
        "scrollback_limit_bytes",
    )?;
    merge_opt(
        &mut target.mouse_scroll_multiplier,
        json_update.mouse_scroll_multiplier,
        "mouse_scroll_multiplier",
    )?;
    merge_opt(
        &mut target.copy_on_select,
        json_update.copy_on_select,
        "copy_on_select",
    )?;
    merge_opt(
        &mut target.macos_option_as_alt,
        json_update.macos_option_as_alt,
        "macos_option_as_alt",
    )?;
    merge_opt(
        &mut target.mouse_hide_while_typing,
        json_update.mouse_hide_while_typing,
        "mouse_hide_while_typing",
    )?;
    merge_opt(
        &mut target.clipboard_write_policy,
        json_update.clipboard_write_policy,
        "clipboard_write_policy",
    )?;
    merge_opt(
        &mut target.clipboard_paste_protection,
        json_update.clipboard_paste_protection,
        "clipboard_paste_protection",
    )?;
    merge_opt(
        &mut target.predictive_echo,
        json_update.predictive_echo,
        "predictive_echo",
    )?;
    Ok(())
}

/// Parses `owo-mux ctl settings set [options...]`.
fn parse_ctl_settings_set(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut theme_preset: Option<ThemePreset> = None;
    let mut custom_palette_id: Option<String> = None;
    let mut attention_color: Option<AttentionColorUpdate> = None;
    let mut icon_pack: Option<IconPackId> = None;
    let mut custom_buddy_id: Option<Option<String>> = None;
    let mut apply_to_all = false;
    let mut show_inline_buddies: Option<bool> = None;
    let mut default_sidebar_mode: Option<DefaultSidebarMode> = None;
    let mut terminal_font_size_px: Option<u8> = None;
    let mut ambient_visible: Option<bool> = None;
    let mut ambient_preset: Option<AmbientPreset> = None;
    let mut custom_ambient_id: Option<String> = None;
    let mut dangerously_skip_permissions: Option<bool> = None;
    let mut confirm_close_session: Option<bool> = None;
    let mut keep_alive_enabled: Option<bool> = None;
    let mut debug_mode: Option<bool> = None;
    let mut notifications = NotificationSettingsUpdate::default();
    let mut status_bar = StatusBarSettingsUpdate::default();
    let mut terminal = TerminalSettingsUpdate::default();
    let mut terminal_json: Option<TerminalSettingsUpdate> = None;
    let mut reset_terminal_defaults = false;
    let mut speak_tab_mode: Option<SpeakTabMode> = None;
    let mut control_tile_hidden: Option<bool> = None;
    let mut local_buddy_pack: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--apply-to-all" {
            apply_to_all = true;
            continue;
        }
        if arg == "--reset-terminal" {
            reset_terminal_defaults = true;
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--theme", &mut cursor)?
            .or(take_validated_option(&arg, "--theme-preset", &mut cursor)?)
        {
            if theme_preset.is_some() || custom_palette_id.is_some() {
                return Err(CliError::InvalidValue {
                    flag: "--theme",
                    message: "option specified more than once".into(),
                });
            }
            let (parsed_preset, parsed_custom) =
                parse_theme_or_custom_palette_arg("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--theme",
                        message: err.to_string(),
                    }
                })?;
            theme_preset = parsed_preset;
            custom_palette_id = parsed_custom;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--attention-color", &mut cursor)? {
            reject_duplicate_option(&attention_color, "--attention-color")?;
            attention_color = Some(
                parse_attention_color_spec("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--attention-color",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--icon-pack", &mut cursor)? {
            reject_duplicate_option(&icon_pack, "--icon-pack")?;
            icon_pack = Some(
                IconPackId::parse(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--icon-pack",
                    message: err.to_string(),
                })?,
            );
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--custom-buddy", &mut cursor)? {
            reject_duplicate_option(&custom_buddy_id, "--custom-buddy")?;
            let normalized = value.trim().to_ascii_lowercase();
            if matches!(normalized.as_str(), "none" | "default" | "clear") {
                custom_buddy_id = Some(None);
            } else {
                let id = validate_asset_id(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--custom-buddy",
                    message: err.to_string(),
                })?;
                custom_buddy_id = Some(Some(id));
            }
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--show-inline-buddies", &mut cursor)?.or(
            take_validated_option(&arg, "--inline-buddies", &mut cursor)?,
        ) {
            reject_duplicate_option(&show_inline_buddies, "--show-inline-buddies")?;
            show_inline_buddies = Some(parse_cli_bool("--show-inline-buddies", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--default-sidebar-mode", &mut cursor)?
            .or(take_validated_option(&arg, "--sidebar-mode", &mut cursor)?)
        {
            reject_duplicate_option(&default_sidebar_mode, "--default-sidebar-mode")?;
            default_sidebar_mode = Some(
                parse_default_sidebar_mode_arg("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--default-sidebar-mode",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-font-size", &mut cursor)?
            .or(take_validated_option(&arg, "--font-size", &mut cursor)?)
        {
            reject_duplicate_option(&terminal_font_size_px, "--terminal-font-size")?;
            let parsed_f64 = value.parse::<f64>().map_err(|_| CliError::InvalidValue {
                flag: "--terminal-font-size",
                message: format!("expected number in 9..=28, got `{value}`"),
            })?;
            terminal_font_size_px = Some(
                parse_terminal_font_size_f64("update_settings", parsed_f64).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--terminal-font-size",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--ambient-visible", &mut cursor)? {
            reject_duplicate_option(&ambient_visible, "--ambient-visible")?;
            ambient_visible = Some(parse_cli_bool("--ambient-visible", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--ambient-preset", &mut cursor)? {
            if ambient_preset.is_some() || custom_ambient_id.is_some() {
                return Err(CliError::InvalidValue {
                    flag: "--ambient-preset",
                    message: "option specified more than once".into(),
                });
            }
            let (parsed_preset, parsed_custom) =
                parse_ambient_or_custom_arg("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--ambient-preset",
                        message: err.to_string(),
                    }
                })?;
            ambient_preset = parsed_preset;
            custom_ambient_id = parsed_custom;
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--dangerously-skip-permissions", &mut cursor)?
        {
            reject_duplicate_option(
                &dangerously_skip_permissions,
                "--dangerously-skip-permissions",
            )?;
            dangerously_skip_permissions =
                Some(parse_cli_bool("--dangerously-skip-permissions", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--confirm-close-session", &mut cursor)? {
            reject_duplicate_option(&confirm_close_session, "--confirm-close-session")?;
            confirm_close_session = Some(parse_cli_bool("--confirm-close-session", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--keep-alive", &mut cursor)? {
            reject_duplicate_option(&keep_alive_enabled, "--keep-alive")?;
            keep_alive_enabled = Some(parse_cli_bool("--keep-alive", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--debug-mode", &mut cursor)? {
            reject_duplicate_option(&debug_mode, "--debug-mode")?;
            debug_mode = Some(parse_cli_bool("--debug-mode", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--speak-tab-mode", &mut cursor)? {
            reject_duplicate_option(&speak_tab_mode, "--speak-tab-mode")?;
            speak_tab_mode =
                Some(
                    SpeakTabMode::parse(&value).map_err(|err| CliError::InvalidValue {
                        flag: "--speak-tab-mode",
                        message: err.to_string(),
                    })?,
                );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--control-tile-hidden", &mut cursor)? {
            reject_duplicate_option(&control_tile_hidden, "--control-tile-hidden")?;
            control_tile_hidden = Some(parse_cli_bool("--control-tile-hidden", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--local-buddy-pack", &mut cursor)? {
            reject_duplicate_option(&local_buddy_pack, "--local-buddy-pack")?;
            local_buddy_pack =
                Some(
                    validate_asset_id(&value).map_err(|err| CliError::InvalidValue {
                        flag: "--local-buddy-pack",
                        message: err.to_string(),
                    })?,
                );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--toast-enabled", &mut cursor)? {
            reject_duplicate_option(&notifications.toast_enabled, "--toast-enabled")?;
            notifications.toast_enabled = Some(parse_cli_bool("--toast-enabled", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--bell-enabled", &mut cursor)? {
            reject_duplicate_option(&notifications.bell_enabled, "--bell-enabled")?;
            notifications.bell_enabled = Some(parse_cli_bool("--bell-enabled", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--auto-dismiss", &mut cursor)? {
            reject_duplicate_option(&notifications.auto_dismiss, "--auto-dismiss")?;
            notifications.auto_dismiss = Some(parse_cli_bool("--auto-dismiss", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--auto-dismiss-secs", &mut cursor)? {
            reject_duplicate_option(&notifications.auto_dismiss_secs, "--auto-dismiss-secs")?;
            let parsed_f64 = value.parse::<f64>().map_err(|_| CliError::InvalidValue {
                flag: "--auto-dismiss-secs",
                message: format!("expected number in 2..=60, got `{value}`"),
            })?;
            notifications.auto_dismiss_secs = Some(
                parse_toast_auto_dismiss_secs_f64("update_settings", parsed_f64).map_err(
                    |err| CliError::InvalidValue {
                        flag: "--auto-dismiss-secs",
                        message: err.to_string(),
                    },
                )?,
            );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--notify-on-attention", &mut cursor)? {
            reject_duplicate_option(&notifications.notify_on_attention, "--notify-on-attention")?;
            notifications.notify_on_attention =
                Some(parse_cli_bool("--notify-on-attention", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--notify-on-error", &mut cursor)? {
            reject_duplicate_option(&notifications.notify_on_error, "--notify-on-error")?;
            notifications.notify_on_error = Some(parse_cli_bool("--notify-on-error", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--notify-on-info", &mut cursor)? {
            reject_duplicate_option(&notifications.notify_on_info, "--notify-on-info")?;
            notifications.notify_on_info = Some(parse_cli_bool("--notify-on-info", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--toast-info-color", &mut cursor)? {
            reject_duplicate_option(&notifications.toast_info_color, "--toast-info-color")?;
            notifications.toast_info_color = Some(
                parse_attention_color_spec("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--toast-info-color",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--toast-attention-color", &mut cursor)? {
            reject_duplicate_option(
                &notifications.toast_attention_color,
                "--toast-attention-color",
            )?;
            notifications.toast_attention_color = Some(
                parse_attention_color_spec("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--toast-attention-color",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--toast-error-color", &mut cursor)? {
            reject_duplicate_option(&notifications.toast_error_color, "--toast-error-color")?;
            notifications.toast_error_color = Some(
                parse_attention_color_spec("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--toast-error-color",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--toast-success-color", &mut cursor)? {
            reject_duplicate_option(&notifications.toast_success_color, "--toast-success-color")?;
            notifications.toast_success_color = Some(
                parse_attention_color_spec("update_settings", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--toast-success-color",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--status-bar-visible", &mut cursor)? {
            reject_duplicate_option(&status_bar.visible, "--status-bar-visible")?;
            status_bar.visible = Some(parse_cli_bool("--status-bar-visible", &value)?);
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--status-bar-show-context-window", &mut cursor)?
        {
            reject_duplicate_option(
                &status_bar.show_context_window,
                "--status-bar-show-context-window",
            )?;
            status_bar.show_context_window =
                Some(parse_cli_bool("--status-bar-show-context-window", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--status-bar-show-5h-quota", &mut cursor)?
        {
            reject_duplicate_option(&status_bar.show_5h_quota, "--status-bar-show-5h-quota")?;
            status_bar.show_5h_quota = Some(parse_cli_bool("--status-bar-show-5h-quota", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--status-bar-show-7d-quota", &mut cursor)?
        {
            reject_duplicate_option(&status_bar.show_7d_quota, "--status-bar-show-7d-quota")?;
            status_bar.show_7d_quota = Some(parse_cli_bool("--status-bar-show-7d-quota", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--status-bar-show-pace", &mut cursor)? {
            reject_duplicate_option(&status_bar.show_pace, "--status-bar-show-pace")?;
            status_bar.show_pace = Some(parse_cli_bool("--status-bar-show-pace", &value)?);
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--status-bar-show-subagents", &mut cursor)?
        {
            reject_duplicate_option(&status_bar.show_subagents, "--status-bar-show-subagents")?;
            status_bar.show_subagents =
                Some(parse_cli_bool("--status-bar-show-subagents", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--status-bar-show-folder", &mut cursor)? {
            reject_duplicate_option(&status_bar.show_folder, "--status-bar-show-folder")?;
            status_bar.show_folder = Some(parse_cli_bool("--status-bar-show-folder", &value)?);
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--status-bar-show-audit-button", &mut cursor)?
        {
            reject_duplicate_option(
                &status_bar.show_audit_button,
                "--status-bar-show-audit-button",
            )?;
            status_bar.show_audit_button =
                Some(parse_cli_bool("--status-bar-show-audit-button", &value)?);
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--status-bar-show-system-summary", &mut cursor)?
        {
            reject_duplicate_option(
                &status_bar.show_system_summary,
                "--status-bar-show-system-summary",
            )?;
            status_bar.show_system_summary =
                Some(parse_cli_bool("--status-bar-show-system-summary", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-font-family", &mut cursor)? {
            reject_duplicate_option(&terminal.font_family, "--terminal-font-family")?;
            terminal.font_family =
                Some(
                    validate_font_family(&value).map_err(|err| CliError::InvalidValue {
                        flag: "--terminal-font-family",
                        message: err.to_string(),
                    })?,
                );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-line-height", &mut cursor)? {
            reject_duplicate_option(&terminal.line_height_percent, "--terminal-line-height")?;
            terminal.line_height_percent = Some(parse_cli_bounded_u16(
                "--terminal-line-height",
                &value,
                MIN_TERMINAL_LINE_HEIGHT_PERCENT,
                MAX_TERMINAL_LINE_HEIGHT_PERCENT,
            )?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-ligatures", &mut cursor)? {
            reject_duplicate_option(&terminal.font_ligatures, "--terminal-ligatures")?;
            terminal.font_ligatures = Some(parse_cli_bool("--terminal-ligatures", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-cursor-style", &mut cursor)? {
            reject_duplicate_option(&terminal.cursor_style, "--terminal-cursor-style")?;
            terminal.cursor_style =
                Some(
                    TerminalCursorStyle::parse(&value).map_err(|err| CliError::InvalidValue {
                        flag: "--terminal-cursor-style",
                        message: err.to_string(),
                    })?,
                );
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-cursor-blink", &mut cursor)? {
            reject_duplicate_option(&terminal.cursor_blink, "--terminal-cursor-blink")?;
            terminal.cursor_blink =
                Some(parse_cli_nullable_bool("--terminal-cursor-blink", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-cursor-opacity", &mut cursor)?
        {
            reject_duplicate_option(
                &terminal.cursor_opacity_percent,
                "--terminal-cursor-opacity",
            )?;
            terminal.cursor_opacity_percent = Some(parse_cli_bounded_u8(
                "--terminal-cursor-opacity",
                &value,
                MIN_CURSOR_OPACITY_PERCENT,
                MAX_CURSOR_OPACITY_PERCENT,
            )?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-cursor-color", &mut cursor)? {
            reject_duplicate_option(&terminal.cursor_color, "--terminal-cursor-color")?;
            terminal.cursor_color =
                Some(parse_cli_nullable_hex("--terminal-cursor-color", &value)?);
            continue;
        }
        if let Some(value) =
            take_non_empty_option(&arg, "--terminal-cursor-text-color", &mut cursor)?
        {
            reject_duplicate_option(&terminal.cursor_text_color, "--terminal-cursor-text-color")?;
            terminal.cursor_text_color = Some(parse_cli_nullable_hex(
                "--terminal-cursor-text-color",
                &value,
            )?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-palette", &mut cursor)? {
            reject_duplicate_option(&terminal.ansi_palette_preset, "--terminal-palette")?;
            terminal.ansi_palette_preset =
                Some(TerminalPalettePreset::parse(&value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--terminal-palette",
                        message: err.to_string(),
                    }
                })?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-bg", &mut cursor)? {
            reject_duplicate_option(&terminal.background_color, "--terminal-bg")?;
            terminal.background_color = Some(parse_cli_nullable_hex("--terminal-bg", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-fg", &mut cursor)? {
            reject_duplicate_option(&terminal.foreground_color, "--terminal-fg")?;
            terminal.foreground_color = Some(parse_cli_nullable_hex("--terminal-fg", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-selection-bg", &mut cursor)? {
            reject_duplicate_option(&terminal.selection_background, "--terminal-selection-bg")?;
            terminal.selection_background =
                Some(parse_cli_nullable_hex("--terminal-selection-bg", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-selection-fg", &mut cursor)? {
            reject_duplicate_option(&terminal.selection_foreground, "--terminal-selection-fg")?;
            terminal.selection_foreground =
                Some(parse_cli_nullable_hex("--terminal-selection-fg", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-bold-is-bright", &mut cursor)?
        {
            reject_duplicate_option(&terminal.bold_is_bright, "--terminal-bold-is-bright")?;
            terminal.bold_is_bright = Some(parse_cli_bool("--terminal-bold-is-bright", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-min-contrast", &mut cursor)? {
            reject_duplicate_option(&terminal.minimum_contrast_tenths, "--terminal-min-contrast")?;
            terminal.minimum_contrast_tenths = Some(parse_cli_min_contrast_tenths(
                "--terminal-min-contrast",
                &value,
            )?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-padding-x", &mut cursor)? {
            reject_duplicate_option(&terminal.padding_x_px, "--terminal-padding-x")?;
            terminal.padding_x_px = Some(parse_cli_bounded_u16(
                "--terminal-padding-x",
                &value,
                MIN_TERMINAL_PADDING_PX,
                MAX_TERMINAL_PADDING_PX,
            )?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-padding-y", &mut cursor)? {
            reject_duplicate_option(&terminal.padding_y_px, "--terminal-padding-y")?;
            terminal.padding_y_px = Some(parse_cli_bounded_u16(
                "--terminal-padding-y",
                &value,
                MIN_TERMINAL_PADDING_PX,
                MAX_TERMINAL_PADDING_PX,
            )?);
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--terminal-scrollback-bytes", &mut cursor)?
        {
            reject_duplicate_option(
                &terminal.scrollback_limit_bytes,
                "--terminal-scrollback-bytes",
            )?;
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| CliError::InvalidValue {
                    flag: "--terminal-scrollback-bytes",
                    message: format!(
                        "expected integer in 0..={MAX_SCROLLBACK_LIMIT_BYTES}, got `{value}`"
                    ),
                })?;
            if parsed > MAX_SCROLLBACK_LIMIT_BYTES {
                return Err(CliError::InvalidValue {
                    flag: "--terminal-scrollback-bytes",
                    message: format!(
                        "expected integer in 0..={MAX_SCROLLBACK_LIMIT_BYTES}, got `{parsed}`"
                    ),
                });
            }
            terminal.scrollback_limit_bytes = Some(parsed);
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--terminal-scroll-multiplier", &mut cursor)?
        {
            reject_duplicate_option(
                &terminal.mouse_scroll_multiplier,
                "--terminal-scroll-multiplier",
            )?;
            terminal.mouse_scroll_multiplier = Some(parse_cli_bounded_u8(
                "--terminal-scroll-multiplier",
                &value,
                MIN_MOUSE_SCROLL_MULTIPLIER,
                MAX_MOUSE_SCROLL_MULTIPLIER,
            )?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-copy-on-select", &mut cursor)?
        {
            reject_duplicate_option(&terminal.copy_on_select, "--terminal-copy-on-select")?;
            terminal.copy_on_select = Some(parse_cli_bool("--terminal-copy-on-select", &value)?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-option-as-alt", &mut cursor)? {
            reject_duplicate_option(&terminal.macos_option_as_alt, "--terminal-option-as-alt")?;
            terminal.macos_option_as_alt =
                Some(parse_cli_bool("--terminal-option-as-alt", &value)?);
            continue;
        }
        if let Some(value) =
            take_validated_option(&arg, "--terminal-mouse-hide-while-typing", &mut cursor)?
        {
            reject_duplicate_option(
                &terminal.mouse_hide_while_typing,
                "--terminal-mouse-hide-while-typing",
            )?;
            terminal.mouse_hide_while_typing = Some(parse_cli_bool(
                "--terminal-mouse-hide-while-typing",
                &value,
            )?);
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--terminal-predictive-echo", &mut cursor)?
        {
            reject_duplicate_option(&terminal.predictive_echo, "--terminal-predictive-echo")?;
            terminal.predictive_echo = Some(parse_cli_bool("--terminal-predictive-echo", &value)?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--terminal-clipboard-write", &mut cursor)?
        {
            reject_duplicate_option(
                &terminal.clipboard_write_policy,
                "--terminal-clipboard-write",
            )?;
            terminal.clipboard_write_policy =
                Some(TerminalClipboardWritePolicy::parse(&value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--terminal-clipboard-write",
                        message: err.to_string(),
                    }
                })?);
            continue;
        }
        if let Some(value) = take_raw_option(&arg, "--terminal-json", &mut cursor)? {
            reject_duplicate_option(&terminal_json, "--terminal-json")?;
            let parsed_json = parse_json(&value).map_err(|err| CliError::InvalidValue {
                flag: "--terminal-json",
                message: format!("invalid JSON: {err}"),
            })?;
            let JsonValue::Object(map) = parsed_json else {
                return Err(CliError::InvalidValue {
                    flag: "--terminal-json",
                    message: "expected a JSON object".into(),
                });
            };
            let parsed_update = parse_terminal_settings_update_strict("update_settings", &map)
                .map_err(|err| CliError::InvalidValue {
                    flag: "--terminal-json",
                    message: err.to_string(),
                })?;
            terminal_json = Some(parsed_update);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl settings set",
            argument: arg,
        });
    }

    if let Some(json_update) = terminal_json {
        merge_terminal_json_update(&mut terminal, json_update, terminal_font_size_px)?;
    }

    if theme_preset.is_none()
        && custom_palette_id.is_none()
        && attention_color.is_none()
        && icon_pack.is_none()
        && custom_buddy_id.is_none()
        && !apply_to_all
        && show_inline_buddies.is_none()
        && default_sidebar_mode.is_none()
        && terminal_font_size_px.is_none()
        && ambient_visible.is_none()
        && ambient_preset.is_none()
        && custom_ambient_id.is_none()
        && dangerously_skip_permissions.is_none()
        && confirm_close_session.is_none()
        && keep_alive_enabled.is_none()
        && debug_mode.is_none()
        && notifications.is_empty()
        && status_bar.is_empty()
        && terminal.is_empty()
        && !reset_terminal_defaults
        && speak_tab_mode.is_none()
        && control_tile_hidden.is_none()
        && local_buddy_pack.is_none()
    {
        return Err(CliError::InvalidValue {
            flag: "settings set",
            message: "specify at least one setting option to update".into(),
        });
    }

    if local_buddy_pack.is_some() && matches!(custom_buddy_id, Some(Some(_))) {
        return Err(CliError::InvalidValue {
            flag: "--local-buddy-pack",
            message: "cannot combine `--custom-buddy` and `--local-buddy-pack`".into(),
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::UpdateSettings {
            theme_preset,
            custom_palette_id,
            attention_color,
            icon_pack,
            custom_buddy_id,
            apply_to_all,
            show_inline_buddies,
            default_sidebar_mode,
            terminal_font_size_px,
            ambient_visible,
            ambient_preset,
            custom_ambient_id,
            dangerously_skip_permissions,
            confirm_close_session,
            keep_alive_enabled,
            debug_mode,
            notifications,
            status_bar,
            terminal: Box::new(terminal),
            reset_terminal_defaults,
            speak_tab_mode,
            control_tile_hidden,
            local_buddy_pack,
        },
        socket_path,
    })
}

/// Parses `<group> <action> <positional> [--flag <value>]... [--yes]` into JSON tool args and
/// validates them through `ControlCommand::from_tool_call`, so the CLI and RPC share one boundary check.
fn parse_ctl_tool_args(
    command_name: &'static str,
    actions: &[(&str, &'static str, &str)],
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action = match consume_subcommand_token(command_name, &mut cursor, &mut socket_path)? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };
    let Some(&(_, tool, positional_key)) = actions.iter().find(|(name, ..)| *name == action) else {
        return Err(CliError::UnknownArgument {
            command: command_name,
            argument: action,
        });
    };
    const FLAG_KEYS: [(&str, &str); 4] = [
        ("--ssh", "ssh_alias"),
        ("--label", "label"),
        ("--tmux-session", "tmux_session"),
        ("--cwd", "default_working_directory"),
    ];
    let mut args = BTreeMap::new();
    if tool == "manage_addon" {
        args.insert("action".to_string(), JsonValue::String(action));
    }
    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--yes" && tool != "add_remote_host" {
            args.insert("confirm".to_string(), JsonValue::Bool(true));
            continue;
        }
        let mut matched = false;
        for (flag, key) in FLAG_KEYS {
            if tool == "add_remote_host"
                && let Some(value) = take_validated_option(&arg, flag, &mut cursor)?
            {
                if args
                    .insert(key.to_string(), JsonValue::String(value))
                    .is_some()
                {
                    return Err(CliError::InvalidValue {
                        flag,
                        message: "option specified more than once".into(),
                    });
                }
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        if arg.starts_with('-') || args.contains_key(positional_key) {
            return Err(CliError::UnknownArgument {
                command: command_name,
                argument: arg,
            });
        }
        args.insert(positional_key.to_string(), JsonValue::String(arg));
    }
    let command =
        ControlCommand::from_tool_call(tool, &JsonValue::Object(args)).map_err(|err| {
            CliError::InvalidValue {
                flag: command_name,
                message: err.to_string(),
            }
        })?;
    Ok(CliCommand::Ctl {
        command,
        socket_path,
    })
}

/// Parses `owo-mux ctl toast (send | dismiss) ...`.
fn parse_ctl_toast_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl toast", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "send" => parse_ctl_toast_send(cursor, socket_path),
        "dismiss" => parse_ctl_toast_dismiss(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "code-buddy ctl toast",
            argument: action,
        }),
    }
}

/// Parses `code-buddy ctl toast send [--kind <kind>] --title <text> [--body <text>] [--session <id>] [--action <open_settings|configure>] [--action-label <text>]`.
fn parse_ctl_toast_send(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut kind: Option<ToastKind> = None;
    let mut title: Option<String> = None;
    let mut body: Option<String> = None;
    let mut session_id: Option<SessionId> = None;
    let mut action: Option<ToastActionRequest> = None;
    let mut action_label: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--kind", &mut cursor)? {
            reject_duplicate_option(&kind, "--kind")?;
            kind = Some(ToastKind::parse("send_toast", &value).map_err(|err| {
                CliError::InvalidValue {
                    flag: "--kind",
                    message: err.to_string(),
                }
            })?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--title", &mut cursor)? {
            reject_duplicate_option(&title, "--title")?;
            title = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--body", &mut cursor)? {
            reject_duplicate_option(&body, "--body")?;
            body = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--session", &mut cursor)? {
            reject_duplicate_option(&session_id, "--session")?;
            session_id = Some(parse_session_id_str("send_toast", &value).map_err(|err| {
                CliError::InvalidValue {
                    flag: "--session",
                    message: err.to_string(),
                }
            })?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--action", &mut cursor)? {
            reject_duplicate_option(&action, "--action")?;
            action = Some(parse_toast_action_arg("send_toast", &value).map_err(|err| {
                CliError::InvalidValue {
                    flag: "--action",
                    message: err.to_string(),
                }
            })?);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--action-label", &mut cursor)? {
            reject_duplicate_option(&action_label, "--action-label")?;
            action_label = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "code-buddy ctl toast send",
            argument: arg,
        });
    }

    let Some(title) = title else {
        return Err(CliError::MissingValue("--title"));
    };
    if action_label.is_some() && action.is_none() {
        return Err(CliError::InvalidValue {
            flag: "--action-label",
            message: "`--action-label` requires `--action`".into(),
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::SendToast {
            kind: kind.unwrap_or(ToastKind::Info),
            title,
            body,
            session_id,
            action,
            action_label,
        },
        socket_path,
    })
}

/// Parses `code-buddy ctl toast dismiss [<toast_id>]`.
fn parse_ctl_toast_dismiss(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut toast_id: Option<ToastId> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::UnknownArgument {
                command: "code-buddy ctl toast dismiss",
                argument: arg,
            });
        }
        if toast_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "code-buddy ctl toast dismiss",
                argument: arg,
            });
        }
        let raw_digits = arg.trim().strip_prefix("toast-").unwrap_or(arg.trim());
        let parsed = (!raw_digits.is_empty()
            && raw_digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| raw_digits.parse::<u64>().ok())
        .flatten()
        .filter(|&id| id > 0 && id <= i64::MAX as u64)
        .ok_or_else(|| CliError::InvalidValue {
            flag: "<toast_id>",
            message: format!(
                "expected positive integer toast id (1..={}), got `{arg}`",
                i64::MAX
            ),
        })?;
        toast_id = Some(ToastId::new(parsed));
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::DismissToasts { toast_id },
        socket_path,
    })
}

/// Parses `open` or `close` for `owo-mux ctl ui <target> (open | close)` subcommands (`RULE-027`).
fn parse_cli_open_close(flag: &'static str, raw: &str) -> Result<bool, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "open" => Ok(true),
        "close" => Ok(false),
        _ => Err(CliError::InvalidValue {
            flag,
            message: format!("expected `open` or `close`, got `{raw}`"),
        }),
    }
}

/// Parses `owo-mux ctl ui <settings|kanban|ticket-detail|runbook-popover|command-palette|icon-picker|ambient-picker|system-monitor|session-tracker|sidebar-mode|right-tab> ...`.
fn parse_ctl_ui_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let target = match consume_subcommand_token("owo-mux ctl ui", &mut cursor, &mut socket_path)? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };

    match target.as_str() {
        "open" => parse_ctl_ui_open(cursor, socket_path),
        "close" => parse_ctl_no_arg_command(
            "owo-mux ctl ui close",
            ControlCommand::CloseCenterView,
            cursor,
            socket_path,
        ),
        "settings" => parse_ctl_ui_settings(cursor, socket_path),
        "kanban" => parse_ctl_ui_open_close(
            "owo-mux ctl ui kanban",
            |open| UiNavigationTarget::Kanban { open },
            cursor,
            socket_path,
        ),
        "ambient-picker" | "ambient_picker" => parse_ctl_ui_open_close(
            "owo-mux ctl ui ambient-picker",
            |open| UiNavigationTarget::AmbientPicker { open },
            cursor,
            socket_path,
        ),
        "system-monitor" | "system_monitor" => parse_ctl_ui_open_close(
            "owo-mux ctl ui system-monitor",
            |open| UiNavigationTarget::SystemMonitor { open },
            cursor,
            socket_path,
        ),
        "session-tracker" | "session_tracker" => parse_ctl_ui_open_close(
            "owo-mux ctl ui session-tracker",
            |open| UiNavigationTarget::SessionTracker { open },
            cursor,
            socket_path,
        ),
        "debug-hud" | "debug_hud" => parse_ctl_ui_open_close(
            "owo-mux ctl ui debug-hud",
            |open| UiNavigationTarget::DebugHud { open },
            cursor,
            socket_path,
        ),
        "ticket-detail" | "ticket_detail" => parse_ctl_ui_ticket_target(
            "owo-mux ctl ui ticket-detail",
            "ticket-detail open",
            |open, ticket_id| UiNavigationTarget::TicketDetail { open, ticket_id },
            cursor,
            socket_path,
        ),
        "runbook-popover" | "runbook_popover" => parse_ctl_ui_ticket_target(
            "owo-mux ctl ui runbook-popover",
            "runbook-popover open",
            |open, ticket_id| UiNavigationTarget::RunbookPopover { open, ticket_id },
            cursor,
            socket_path,
        ),
        "command-palette" | "command_palette" => parse_ctl_ui_command_palette(cursor, socket_path),
        "icon-picker" | "icon_picker" => parse_ctl_ui_icon_picker(cursor, socket_path),
        "sidebar-mode" | "sidebar_mode" => {
            let raw_mode = match parse_single_positional_arg(
                "owo-mux ctl ui sidebar-mode",
                "<expanded|condensed>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            let mode: SidebarMode =
                parse_sidebar_mode_arg("navigate_ui", &raw_mode).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "<expanded|condensed>",
                        message: err.to_string(),
                    }
                })?;
            Ok(CliCommand::Ctl {
                command: ControlCommand::NavigateUi {
                    target: UiNavigationTarget::SidebarMode(mode),
                },
                socket_path,
            })
        }
        "right-tab" | "right_tab" => {
            let raw_tab = match parse_single_positional_arg(
                "owo-mux ctl ui right-tab",
                "<tickets|artifacts>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            let tab: RightDrawerTab =
                parse_right_drawer_tab_arg("navigate_ui", &raw_tab).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "<tickets|artifacts>",
                        message: err.to_string(),
                    }
                })?;
            Ok(CliCommand::Ctl {
                command: ControlCommand::NavigateUi {
                    target: UiNavigationTarget::RightTab(tab),
                },
                socket_path,
            })
        }
        "borderless-fullscreen" | "borderless_fullscreen" => {
            let raw_action = match parse_single_positional_arg(
                "owo-mux ctl ui borderless-fullscreen",
                "<on|off|toggle>",
                &mut cursor,
                &mut socket_path,
            )? {
                SinglePositionalScan::Help => return Ok(CliCommand::Help),
                SinglePositionalScan::Value(val) => val,
            };
            let enabled = match raw_action.trim().to_ascii_lowercase().as_str() {
                "on" | "enter" | "open" => Some(true),
                "off" | "exit" | "close" => Some(false),
                "toggle" => None,
                _ => {
                    return Err(CliError::InvalidValue {
                        flag: "<on|off|toggle>",
                        message: format!(
                            "unknown borderless-fullscreen action `{raw_action}` (expected on, off, or toggle)"
                        ),
                    });
                }
            };
            Ok(CliCommand::Ctl {
                command: ControlCommand::NavigateUi {
                    target: UiNavigationTarget::BorderlessFullScreen { enabled },
                },
                socket_path,
            })
        }
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl ui",
            argument: target,
        }),
    }
}

/// Parses `owo-mux ctl debug (hud [--open <bool>] | bench)`.
fn parse_ctl_debug_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let subcommand =
        match consume_subcommand_token("owo-mux ctl debug", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };

    match subcommand.as_str() {
        "hud" => parse_ctl_debug_hud(cursor, socket_path),
        "bench" => parse_ctl_no_arg_command(
            "owo-mux ctl debug bench",
            ControlCommand::RunDebugBenchmark,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "owo-mux ctl debug",
            argument: subcommand,
        }),
    }
}

/// Parses `owo-mux ctl debug hud [--open <bool>]`.
fn parse_ctl_debug_hud(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut open: Option<bool> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--open", &mut cursor)? {
            reject_duplicate_option(&open, "--open")?;
            open = Some(parse_cli_bool("--open", &value)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl debug hud",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ToggleDebugHud { open },
        socket_path,
    })
}

/// Parses `owo-mux ctl ui open --surface <surface> [--path <route>]` (or positional `<surface>`).
fn parse_ctl_ui_open(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut raw_surface: Option<String> = None;
    let mut raw_path: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--surface", &mut cursor)? {
            reject_duplicate_option(&raw_surface, "--surface")?;
            raw_surface = Some(value);
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--path", &mut cursor)? {
            reject_duplicate_option(&raw_path, "--path")?;
            raw_path = Some(value);
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::UnknownArgument {
                command: "owo-mux ctl ui open",
                argument: arg,
            });
        }
        reject_duplicate_option(&raw_surface, "--surface")?;
        raw_surface = Some(arg);
    }

    let surface_str = raw_surface.ok_or_else(|| CliError::InvalidValue {
        flag: "--surface",
        message:
            "missing required surface (`config|mux|speak|hardware|macros|maker|harness|install|approve|print`)"
                .into(),
    })?;
    let surface = OwOUiSurface::parse(&surface_str).ok_or_else(|| CliError::InvalidValue {
        flag: "--surface",
        message: format!(
            "unknown surface `{surface_str}` (expected config, mux, speak, hardware, macros, maker, harness, install, approve, or print)"
        ),
    })?;
    let target = OwOUiWebViewTarget::new(surface, raw_path.as_deref()).map_err(|err| {
        CliError::InvalidValue {
            flag: "--path",
            message: err.to_string(),
        }
    })?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::OpenUiSurface { target },
        socket_path,
    })
}

/// Parses `owo-mux ctl ui settings (open [--tab <appearance|terminal|workspace|alerts|hosts>] | close)`.
fn parse_ctl_ui_settings(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let raw_action =
        match consume_subcommand_token("owo-mux ctl ui settings", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    let open = parse_cli_open_close("<open|close>", &raw_action)?;
    let mut tab: Option<SettingsTab> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--tab", &mut cursor)? {
            if !open {
                return Err(CliError::InvalidValue {
                    flag: "--tab",
                    message: "`--tab` is only valid with `settings open`".into(),
                });
            }
            reject_duplicate_option(&tab, "--tab")?;
            tab = Some(
                SettingsTab::parse(&value).map_err(|err| CliError::InvalidValue {
                    flag: "--tab",
                    message: err.to_string(),
                })?,
            );
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl ui settings",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::NavigateUi {
            target: UiNavigationTarget::Settings { open, tab },
        },
        socket_path,
    })
}

/// Parses a simple `owo-mux ctl ui <target> (open | close)` subcommand (`RULE-027`).
fn parse_ctl_ui_open_close<F>(
    command_name: &'static str,
    build: F,
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError>
where
    F: FnOnce(bool) -> UiNavigationTarget,
{
    let raw_action = match parse_single_positional_arg(
        command_name,
        "<open|close>",
        &mut cursor,
        &mut socket_path,
    )? {
        SinglePositionalScan::Help => return Ok(CliCommand::Help),
        SinglePositionalScan::Value(val) => val,
    };
    let open = parse_cli_open_close("<open|close>", &raw_action)?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::NavigateUi {
            target: build(open),
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl ui <ticket-detail|runbook-popover> (open --ticket <id> | close)` (`RULE-027`).
fn parse_ctl_ui_ticket_target<F>(
    command_name: &'static str,
    open_context_label: &'static str,
    build: F,
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError>
where
    F: FnOnce(bool, Option<TicketId>) -> UiNavigationTarget,
{
    let raw_action = match consume_subcommand_token(command_name, &mut cursor, &mut socket_path)? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };
    let open = parse_cli_open_close("<open|close>", &raw_action)?;
    let mut ticket_id: Option<TicketId> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--ticket", &mut cursor)? {
            if !open {
                return Err(CliError::InvalidValue {
                    flag: "--ticket",
                    message: format!("`--ticket` is only valid with `{open_context_label}`"),
                });
            }
            reject_duplicate_option(&ticket_id, "--ticket")?;
            ticket_id = Some(TicketId::new(value));
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: command_name,
            argument: arg,
        });
    }

    if open && ticket_id.is_none() {
        return Err(CliError::MissingValue("--ticket"));
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::NavigateUi {
            target: build(open, ticket_id),
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl ui command-palette (open [--query <text>] | close)`.
fn parse_ctl_ui_command_palette(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let raw_action = match consume_subcommand_token(
        "owo-mux ctl ui command-palette",
        &mut cursor,
        &mut socket_path,
    )? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };
    let open = parse_cli_open_close("<open|close>", &raw_action)?;
    let mut query: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_raw_option(&arg, "--query", &mut cursor)? {
            if !open {
                return Err(CliError::InvalidValue {
                    flag: "--query",
                    message: "`--query` is only valid with `command-palette open`".into(),
                });
            }
            reject_duplicate_option(&query, "--query")?;
            query = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl ui command-palette",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::NavigateUi {
            target: UiNavigationTarget::CommandPalette { open, query },
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl ui icon-picker (open [--session <id>] | close)`.
fn parse_ctl_ui_icon_picker(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let raw_action = match consume_subcommand_token(
        "owo-mux ctl ui icon-picker",
        &mut cursor,
        &mut socket_path,
    )? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };
    let open = parse_cli_open_close("<open|close>", &raw_action)?;
    let mut session_id: Option<SessionId> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if let Some(value) = take_validated_option(&arg, "--session", &mut cursor)? {
            if !open {
                return Err(CliError::InvalidValue {
                    flag: "--session",
                    message: "`--session` is only valid with `icon-picker open`".into(),
                });
            }
            reject_duplicate_option(&session_id, "--session")?;
            session_id = Some(parse_cli_session_id("--session", &value)?);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl ui icon-picker",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::NavigateUi {
            target: UiNavigationTarget::IconPicker { open, session_id },
        },
        socket_path,
    })
}

/// Parses `owo-mux ctl screenshot [--window main|settings] [--open] [--output <path>]`.
fn parse_ctl_screenshot_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let mut window: Option<ScreenshotWindow> = None;
    let mut open = false;
    let mut output: Option<String> = None;

    while let Some(arg) = cursor.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(CliCommand::Help);
        }
        if try_consume_socket_flag(&arg, &mut cursor, &mut socket_path, true)? {
            continue;
        }
        if arg == "--open" {
            open = true;
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--window", &mut cursor)? {
            reject_duplicate_option(&window, "--window")?;
            window = Some(
                ScreenshotWindow::parse("capture_screenshot", &value).map_err(|err| {
                    CliError::InvalidValue {
                        flag: "--window",
                        message: err.to_string(),
                    }
                })?,
            );
            continue;
        }
        if let Some(value) = take_non_empty_option(&arg, "--output", &mut cursor)? {
            reject_duplicate_option(&output, "--output")?;
            output = Some(value);
            continue;
        }
        return Err(CliError::UnknownArgument {
            command: "owo-mux ctl screenshot",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::CaptureScreenshot {
            window: window.unwrap_or(ScreenshotWindow::Main),
            open,
            output,
        },
        socket_path,
    })
}

/// Rejects repeated single-value options loudly instead of silently overwriting earlier values (`PROG-075`).
fn reject_duplicate_option<T>(existing: &Option<T>, flag: &'static str) -> Result<(), CliError> {
    if existing.is_some() {
        return Err(CliError::InvalidValue {
            flag,
            message: format!("`{flag}` may only be specified once"),
        });
    }
    Ok(())
}

/// Consumes `--socket <path>` or `--socket=<path>` if `arg` matches, updating `socket_path` (`RULE-027`).
fn try_consume_socket_flag(
    arg: &str,
    cursor: &mut std::vec::IntoIter<String>,
    socket_path: &mut Option<PathBuf>,
    reject_duplicate: bool,
) -> Result<bool, CliError> {
    try_consume_path_flag(arg, "--socket", cursor, socket_path, reject_duplicate)
}

/// Consumes a path-taking `--flag <path>` or `--flag=<path>`, optionally rejecting duplicates (`RULE-027`).
fn try_consume_path_flag(
    arg: &str,
    flag: &'static str,
    cursor: &mut std::vec::IntoIter<String>,
    target: &mut Option<PathBuf>,
    reject_duplicate: bool,
) -> Result<bool, CliError> {
    if let Some(rest) = arg.strip_prefix(flag)
        && let Some(value) = rest.strip_prefix('=')
    {
        if reject_duplicate {
            reject_duplicate_option(target, flag)?;
        }
        *target = Some(validate_flag_value(flag, value)?);
        return Ok(true);
    }
    if arg == flag {
        if reject_duplicate {
            reject_duplicate_option(target, flag)?;
        }
        let value = cursor.next().ok_or(CliError::MissingValue(flag))?;
        *target = Some(validate_flag_value(flag, &value)?);
        return Ok(true);
    }
    Ok(false)
}

/// Parses `--flag <val>` or `--flag=<val>`, preserving arbitrary raw strings including `-`-prefixed values (such as `--arg -lic` or `--text -v`).
fn take_raw_option(
    arg: &str,
    flag: &'static str,
    cursor: &mut std::vec::IntoIter<String>,
) -> Result<Option<String>, CliError> {
    if let Some(rest) = arg.strip_prefix(flag)
        && let Some(value) = rest.strip_prefix('=')
    {
        return Ok(Some(value.to_string()));
    }
    if arg == flag {
        let value = cursor.next().ok_or(CliError::MissingValue(flag))?;
        return Ok(Some(value));
    }
    Ok(None)
}

/// Parses `--flag <val>` or `--flag=<val>`, returning `MissingValue` only when absent or followed by another `--flag`,
/// while forwarding explicit `=` values and negative numeric tokens (such as `-1`) to the caller's typed validator.
fn take_validated_option(
    arg: &str,
    flag: &'static str,
    cursor: &mut std::vec::IntoIter<String>,
) -> Result<Option<String>, CliError> {
    if let Some(rest) = arg.strip_prefix(flag)
        && let Some(value) = rest.strip_prefix('=')
    {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(CliError::MissingValue(flag));
        }
        return Ok(Some(trimmed.to_string()));
    }
    if arg == flag {
        let raw = cursor.next().ok_or(CliError::MissingValue(flag))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CliError::MissingValue(flag));
        }
        let is_negative_number = trimmed
            .strip_prefix('-')
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
        if trimmed.starts_with('-') && !is_negative_number {
            return Err(CliError::MissingValue(flag));
        }
        return Ok(Some(trimmed.to_string()));
    }
    Ok(None)
}

/// Parses `--flag <val>` or `--flag=<val>`, trimming and rejecting empty or non-`=` flag-like values.
fn take_non_empty_option(
    arg: &str,
    flag: &'static str,
    cursor: &mut std::vec::IntoIter<String>,
) -> Result<Option<String>, CliError> {
    if let Some(rest) = arg.strip_prefix(flag)
        && let Some(value) = rest.strip_prefix('=')
    {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(CliError::MissingValue(flag));
        }
        return Ok(Some(trimmed.to_string()));
    }
    if arg == flag {
        let raw = cursor.next().ok_or(CliError::MissingValue(flag))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Err(CliError::MissingValue(flag));
        }
        return Ok(Some(trimmed.to_string()));
    }
    Ok(None)
}

/// Parses a CLI session identifier (`<n>` or `session-<n>`) via `owo_mux_core::parse_session_id_str` (`RULE-027`).
fn parse_cli_session_id(flag: &'static str, raw: &str) -> Result<SessionId, CliError> {
    parse_session_id_str(flag, raw).map_err(|err| CliError::InvalidValue {
        flag,
        message: err.to_string(),
    })
}

/// Rejects empty or flag-like values passed to path-taking CLI options, returning `CliError::MissingValue`.
fn validate_flag_value(flag: &'static str, raw: &str) -> Result<PathBuf, CliError> {
    if raw.is_empty() || raw.starts_with('-') {
        return Err(CliError::MissingValue(flag));
    }
    Ok(PathBuf::from(raw))
}

/// Callback type executing validated `ControlCommand`s on behalf of `UnixControlListener`.
pub type DispatchFn = Arc<dyn Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync>;
/// Callback returning the snapshot of active OwO Mux PTY root process IDs for peer ancestry enforcement.
///
/// Returns `None` if an internal lock is poisoned so callers fail closed (`ControlPeerOrigin::Unverified`).
pub type PtyPidProvider = Arc<dyn Fn() -> Option<HashSet<u32>> + Send + Sync>;
/// Live snapshot callback returning active local PTY root PIDs and owning `SessionId` mappings (`None` fails closed).
pub type PtySessionPidProvider = Arc<dyn Fn() -> Option<ActivePtyPidSnapshot> + Send + Sync>;
/// macOS `<sys/un.h>` `SOL_LOCAL` socket option level for Unix domain peer credentials.
#[cfg(target_os = "macos")]
const SOL_LOCAL: c_int = 0;
/// macOS `<sys/un.h>` `LOCAL_PEERPID` option retrieving the connecting peer's PID via `getsockopt(2)`.
#[cfg(target_os = "macos")]
const LOCAL_PEERPID: c_int = 2;
/// macOS `<sys/proc_info.h>` `PROC_PIDTBSDINFO` flavor returning `struct proc_bsdinfo` (`pbi_ppid` + `e_tdev`).
#[cfg(target_os = "macos")]
const PROC_PIDTBSDINFO: c_int = 3;
/// Exact macOS ABI size of `struct proc_bsdinfo` (`<sys/proc_info.h>`).
#[cfg(target_os = "macos")]
const EXPECTED_PROC_BSDINFO_BYTES: usize = 136;
/// macOS `<sys/param.h>` `MAXCOMLEN` (16 bytes) inside `struct proc_bsdinfo`.
#[cfg(target_os = "macos")]
const MACOS_MAXCOMLEN: usize = 16;

/// Optional callback invoked when a `prompt-user` Micro-Approval Card is staged over `control.sock`.
pub type ApprovalStagedCallback = Arc<dyn Fn(&StagedApprovalCard) + Send + Sync>;

/// Running `0o600` Unix domain socket server hosted by the GPUI desktop app (and integration tests).
///
/// Uses a blocking `UnixListener::accept` loop (zero idle battery wakeups), enforces server-side
/// fail-closed `McpPolicy` checks on `"tools/call"` (MCP proxy), validates the local `owo-mux ctl`
/// allowlist on `"ctl/call"`, answers `"health"` without blocking on the UI thread, and cleanly
/// unlinks its own socket file on `Drop` only when its `(dev, ino)` still matches.
pub struct UnixControlListener {
    /// Filesystem path of the bound Unix domain socket, unlinked on `Drop` if still owned.
    socket_path: PathBuf,
    /// `(st_dev, st_ino)` captured immediately after `bind()` so `Drop` never unlinks another instance's socket.
    bound_identity: (u64, u64),
    /// Atomic stop flag observed by the blocking acceptor thread during graceful shutdown.
    shutdown: Arc<AtomicBool>,
    /// Optional zero-polling stage-rect pub/sub hub backing `ctl/watch_stage` streams.
    stage_hub: Option<Arc<StageRectHub>>,
    /// Shared queue of staged Pillar 5 `prompt-user` Micro-Approval Cards.
    approvals: Arc<Mutex<McpApprovalQueue>>,
    /// Optional background `QOS_CLASS_UTILITY` `owod.sock` client (Pillar 1 standalone-first).
    owod_client: Option<OwodClientHandle>,
    /// Background thread running the blocking `UnixListener::accept` loop until `Drop`.
    accept_thread: Option<JoinHandle<()>>,
}

impl UnixControlListener {
    /// Binds a user-only `0o600` Unix domain socket at `socket_path` (dedicated parent dir `0o700`),
    /// cleans up any stale socket left by a dead process without clobbering a live instance,
    /// and starts the background request acceptor with a freshly initialized `UiHeartbeat`.
    pub fn bind<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_heartbeat(
            socket_path,
            policy,
            Arc::new(UiHeartbeat::new_now()),
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket at `socket_path` with a shared lock-free
    /// `UiHeartbeat` so `"health"` requests answer directly on the client thread without ever
    /// blocking on `dispatcher` (`PROG-013`).
    pub fn bind_with_heartbeat<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_heartbeat_and_pty_pids(
            socket_path,
            policy,
            heartbeat,
            Arc::new(|| Some(HashSet::new())),
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket at `socket_path` with a shared `UiHeartbeat`
    /// and a live `pty_pids` provider enforcing macOS `LOCAL_PEERPID` PTY-ancestry isolation on `"ctl/call"`.
    pub fn bind_with_heartbeat_and_pty_pids<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_pids: PtyPidProvider,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_heartbeat_pty_pids_and_stage_hub(
            socket_path,
            policy,
            heartbeat,
            pty_pids,
            None,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket with `UiHeartbeat`, `pty_pids` isolation, and
    /// an optional zero-polling `StageRectHub` for streaming `ctl/watch_stage` NDJSON subscribers.
    pub fn bind_with_heartbeat_pty_pids_and_stage_hub<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_pids: PtyPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        let pty_sessions: PtySessionPidProvider = Arc::new(move || {
            let root_pids = pty_pids()?;
            Some(ActivePtyPidSnapshot {
                root_pids,
                session_by_root_pid: HashMap::new(),
                helper_session_ids: HashSet::new(),
            })
        });
        Self::bind_with_heartbeat_pty_sessions_and_stage_hub(
            socket_path,
            policy,
            heartbeat,
            pty_sessions,
            stage_hub,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket with `UiHeartbeat`, session-aware `pty_sessions`
    /// isolation (for fail-closed cross-session adoption/release/status checks), and an optional
    /// zero-polling `StageRectHub`.
    pub fn bind_with_heartbeat_pty_sessions_and_stage_hub<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        Self::bind_with_approvals(
            socket_path,
            policy,
            heartbeat,
            pty_sessions,
            stage_hub,
            None,
            dispatcher,
        )
    }

    /// Binds a user-only `0o600` Unix domain socket with `UiHeartbeat`, session-aware `pty_sessions`
    /// isolation, an optional `StageRectHub`, and an optional `on_card_staged` callback invoked when
    /// Pillar 5 `prompt-user` decisions stage a Micro-Approval Card.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_with_approvals<F>(
        socket_path: PathBuf,
        policy: McpPolicy,
        heartbeat: Arc<UiHeartbeat>,
        pty_sessions: PtySessionPidProvider,
        stage_hub: Option<Arc<StageRectHub>>,
        on_card_staged: Option<ApprovalStagedCallback>,
        dispatcher: F,
    ) -> Result<Self, ControlError>
    where
        F: Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync + 'static,
    {
        validate_unix_socket_path(&socket_path)?;
        ensure_existing_path_not_unsafe(&socket_path)?;
        prepare_socket_directory(&socket_path)?;

        let listener = bind_with_stale_cleanup(&socket_path)?;

        if let Err(err) =
            fs::set_permissions(&socket_path, Permissions::from_mode(CONTROL_SOCKET_MODE))
        {
            let _ = fs::remove_file(&socket_path);
            return Err(ControlError::Io {
                context: format!("chmod 0600 {}", socket_path.display()),
                message: err.to_string(),
            });
        }

        let meta = fs::symlink_metadata(&socket_path).map_err(|err| {
            let _ = fs::remove_file(&socket_path);
            ControlError::Io {
                context: format!("stat control socket {}", socket_path.display()),
                message: err.to_string(),
            }
        })?;
        let file_type = meta.file_type();
        let actual_mode = meta.permissions().mode() & 0o777;
        if file_type.is_symlink() || !file_type.is_socket() || actual_mode != CONTROL_SOCKET_MODE {
            if file_type.is_socket() && !file_type.is_symlink() {
                let _ = fs::remove_file(&socket_path);
            }
            return Err(ControlError::UnsafeSocketPath {
                path: socket_path,
                reason: format!(
                    "expected non-symlink socket with mode 0o{CONTROL_SOCKET_MODE:03o}, found 0o{actual_mode:03o}"
                ),
            });
        }
        let bound_identity = (meta.dev(), meta.ino());

        let shutdown = Arc::new(AtomicBool::new(false));
        let active_clients = Arc::new(AtomicUsize::new(0));
        let health_overflow_clients = Arc::new(AtomicUsize::new(0));
        let approvals = Arc::new(Mutex::new(McpApprovalQueue::new()));
        let dispatch_arc: DispatchFn = Arc::new(dispatcher);
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_socket_path = Arc::new(socket_path.clone());
        let thread_stage_hub = stage_hub.clone();
        let thread_approvals = Arc::clone(&approvals);

        let owod_client = if should_auto_connect_owod(&socket_path) {
            let owod_policy_provider = Arc::new(move || policy);
            let owod_config = OwodClientConfig::with_defaults(
                owod_policy_provider,
                Arc::clone(&heartbeat),
                Arc::clone(&pty_sessions),
                Arc::clone(&approvals),
                on_card_staged.clone(),
                Arc::clone(&dispatch_arc),
            );
            match OwodClientHandle::spawn(owod_config) {
                Ok(handle) => Some(handle),
                Err(err) => {
                    eprintln!("owo-mux: owod client disabled (standalone mode): {err}");
                    None
                }
            }
        } else {
            None
        };

        let accept_thread = thread::Builder::new()
            .name("owo-mux-control-sock".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    policy,
                    thread_socket_path,
                    heartbeat,
                    pty_sessions,
                    thread_stage_hub,
                    thread_approvals,
                    on_card_staged,
                    dispatch_arc,
                    thread_shutdown,
                    active_clients,
                    health_overflow_clients,
                );
            })
            .map_err(|err| {
                let _ = fs::remove_file(&socket_path);
                ControlError::Io {
                    context: "spawn control socket acceptor thread".into(),
                    message: err.to_string(),
                }
            })?;

        Ok(Self {
            socket_path,
            bound_identity,
            shutdown,
            stage_hub,
            approvals,
            owod_client,
            accept_thread: Some(accept_thread),
        })
    }

    /// Returns a shared handle to the listener's Pillar 5 `McpApprovalQueue`.
    pub fn approvals(&self) -> Arc<Mutex<McpApprovalQueue>> {
        Arc::clone(&self.approvals)
    }
}

impl Drop for UnixControlListener {
    fn drop(&mut self) {
        self.owod_client.take();
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(hub) = &self.stage_hub {
            hub.shutdown();
        }
        // Verify socket identity BEFORE connecting to wake the blocking `accept()` so we never poke another instance.
        let owns_socket = fs::symlink_metadata(&self.socket_path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == self.bound_identity);
        if owns_socket {
            let _ = UnixStream::connect(&self.socket_path);
        }
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        if let Ok(meta) = fs::symlink_metadata(&self.socket_path)
            && (meta.dev(), meta.ino()) == self.bound_identity
        {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

/// Verifies that any pre-existing filesystem entry at `socket_path` is a direct Unix domain socket (never a symlink or regular file).
fn ensure_existing_path_not_unsafe(socket_path: &Path) -> Result<(), ControlError> {
    let meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(ControlError::Io {
                context: format!("inspect existing socket {}", socket_path.display()),
                message: err.to_string(),
            });
        }
    };
    let file_type = meta.file_type();
    if file_type.is_symlink() || !file_type.is_socket() {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "existing path is not a Unix domain socket".into(),
        });
    }
    Ok(())
}

/// Creates or validates the parent directory of `socket_path` as a non-symlink directory,
/// tightening `owo`, `owo/mux`, and dedicated parent directories to `0o700`.
fn prepare_socket_directory(socket_path: &Path) -> Result<(), ControlError> {
    let Some(parent) = socket_path.parent() else {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "control socket path has no parent directory".into(),
        });
    };
    if parent.as_os_str().is_empty() {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "control socket parent directory cannot be empty".into(),
        });
    }

    ensure_private_directory_strict(parent).map_err(|(context, err)| {
        if err.kind() == ErrorKind::InvalidInput {
            ControlError::UnsafeSocketPath {
                path: parent.to_path_buf(),
                reason: format!(
                    "control socket parent path must be a real directory, not a symlink ({context})"
                ),
            }
        } else {
            ControlError::Io {
                context,
                message: err.to_string(),
            }
        }
    })
}

/// Binds `socket_path`, removing a dead stale socket after probing while returning `ControlError::AlreadyListening` if a live listener responds.
fn bind_with_stale_cleanup(socket_path: &Path) -> Result<UnixListener, ControlError> {
    match UnixListener::bind(socket_path) {
        Ok(listener) => Ok(listener),
        Err(err) if err.kind() == ErrorKind::AddrInUse => {
            ensure_existing_path_not_unsafe(socket_path)?;
            match UnixStream::connect(socket_path) {
                Ok(_live_stream) => Err(ControlError::AlreadyListening {
                    path: socket_path.to_path_buf(),
                }),
                Err(probe_err)
                    if matches!(
                        probe_err.kind(),
                        ErrorKind::ConnectionRefused | ErrorKind::NotFound
                    ) =>
                {
                    if let Err(remove_err) = fs::remove_file(socket_path)
                        && remove_err.kind() != ErrorKind::NotFound
                    {
                        return Err(ControlError::Io {
                            context: format!("remove stale socket {}", socket_path.display()),
                            message: remove_err.to_string(),
                        });
                    }
                    UnixListener::bind(socket_path).map_err(|retry_err| {
                        if retry_err.kind() == ErrorKind::AddrInUse {
                            ControlError::AlreadyListening {
                                path: socket_path.to_path_buf(),
                            }
                        } else {
                            ControlError::Io {
                                context: format!("bind control socket {}", socket_path.display()),
                                message: retry_err.to_string(),
                            }
                        }
                    })
                }
                Err(probe_err) => Err(ControlError::Io {
                    context: format!("probe existing socket {}", socket_path.display()),
                    message: probe_err.to_string(),
                }),
            }
        }
        Err(err) => Err(ControlError::Io {
            context: format!("bind control socket {}", socket_path.display()),
            message: err.to_string(),
        }),
    }
}

/// RAII guard that decrements a concurrent client slot counter on drop.
struct ActiveClientGuard {
    /// Shared active-client slot counter decremented when the handler thread exits.
    counter: Arc<AtomicUsize>,
}

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Atomically claims one client slot up to `limit`, returning `None` when the pool is saturated.
fn try_acquire_slot(counter: &Arc<AtomicUsize>, limit: usize) -> Option<ActiveClientGuard> {
    let mut current = counter.load(Ordering::SeqCst);
    while current < limit {
        match counter.compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => {
                return Some(ActiveClientGuard {
                    counter: Arc::clone(counter),
                });
            }
            Err(observed) => current = observed,
        }
    }
    None
}

/// Accepts incoming Unix socket clients until `shutdown` is signaled, verifying peer UID and
/// process ancestry before routing requests across general and health-overflow pools.
#[allow(clippy::too_many_arguments)]
fn accept_loop(
    listener: UnixListener,
    policy: McpPolicy,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
    pty_sessions: PtySessionPidProvider,
    stage_hub: Option<Arc<StageRectHub>>,
    approvals: Arc<Mutex<McpApprovalQueue>>,
    on_card_staged: Option<ApprovalStagedCallback>,
    dispatcher: DispatchFn,
    shutdown: Arc<AtomicBool>,
    active_clients: Arc<AtomicUsize>,
    health_overflow_clients: Arc<AtomicUsize>,
) {
    apply_thread_qos(ThreadQosClass::Utility);
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                if let Err(err) = verify_peer_euid(&stream) {
                    eprintln!("owo-mux control socket rejected peer: {err}");
                    continue;
                }
                let (peer_origin, peer_session_id) =
                    classify_stream_peer_origin(&stream, &pty_sessions);
                if let Some(slot_guard) =
                    try_acquire_slot(&active_clients, MAX_CONCURRENT_CONTROL_CLIENTS)
                {
                    let client_dispatch = Arc::clone(&dispatcher);
                    let client_socket_path = Arc::clone(&socket_path);
                    let client_heartbeat = Arc::clone(&heartbeat);
                    let client_stage_hub = stage_hub.clone();
                    let client_approvals = Arc::clone(&approvals);
                    let client_on_card_staged = on_card_staged.clone();
                    let client_shutdown = Arc::clone(&shutdown);
                    let spawn_result = thread::Builder::new()
                        .name("owo-mux-control-client".into())
                        .spawn(move || {
                            apply_thread_qos(ThreadQosClass::Utility);
                            let _guard = slot_guard;
                            handle_client_stream(
                                stream,
                                policy,
                                peer_origin,
                                peer_session_id,
                                client_socket_path,
                                client_heartbeat,
                                client_stage_hub,
                                client_approvals,
                                client_on_card_staged,
                                client_shutdown,
                                client_dispatch,
                            );
                        });
                    if let Err(err) = spawn_result {
                        eprintln!("owo-mux failed to spawn control client thread: {err}");
                    }
                    continue;
                }

                // When all general client slots are occupied (e.g. blocked `tools/call` requests during
                // a UI stall), use a dedicated overflow pool to serve one-shot `"health"`/`"ping"` probes
                // while rejecting `tools/call` as busy (`PROG-013`).
                if let Some(overflow_guard) =
                    try_acquire_slot(&health_overflow_clients, MAX_HEALTH_OVERFLOW_CLIENTS)
                {
                    let client_socket_path = Arc::clone(&socket_path);
                    let client_heartbeat = Arc::clone(&heartbeat);
                    let spawn_result = thread::Builder::new()
                        .name("owo-mux-health-overflow".into())
                        .spawn(move || {
                            apply_thread_qos(ThreadQosClass::Utility);
                            let _guard = overflow_guard;
                            handle_health_overflow_stream(
                                stream,
                                policy,
                                peer_origin,
                                client_socket_path,
                                client_heartbeat,
                            );
                        });
                    if let Err(err) = spawn_result {
                        eprintln!("owo-mux failed to spawn health overflow thread: {err}");
                    }
                    continue;
                }

                let mut busy_stream = stream;
                let busy_line = jsonrpc_error_line(
                    JsonValue::Null,
                    JSONRPC_INTERNAL_ERROR,
                    "control socket busy: too many concurrent clients",
                );
                let _ = writeln!(busy_stream, "{busy_line}");
            }
            Err(err) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                eprintln!("owo-mux control socket accept error: {err}");
            }
        }
    }
}

/// Checks that a connecting Unix socket peer's effective UID matches this process's effective UID (`CHARTER.md` Pillar 2).
pub fn check_peer_euid_match(peer_uid: u32, self_uid: u32) -> Result<(), String> {
    if peer_uid != self_uid {
        return Err(format!(
            "rejected control socket peer uid {peer_uid} (expected {self_uid})"
        ));
    }
    Ok(())
}

/// Verifies that the raw Unix domain socket descriptor's peer effective UID (`getpeereid(3)`),
/// `LOCAL_PEERTOKEN` `audit_token_t`, and `Security.framework` code-signing identity are valid.
#[cfg(target_os = "macos")]
fn verify_peer_euid_raw_fd(fd: c_int) -> Result<(), String> {
    owo_mux_core::verify_peer_credentials_raw_fd(fd).map(|_| ())
}

/// Verifies that the Unix domain socket peer's effective UID, `LOCAL_PEERTOKEN` `audit_token_t`,
/// and `Security.framework` code-signing identity match this process (`CHARTER.md` Pillar 2).
#[cfg(target_os = "macos")]
pub fn verify_peer_euid(stream: &UnixStream) -> Result<(), String> {
    verify_peer_euid_raw_fd(stream.as_raw_fd())
}

/// Non-macOS stub failing closed on auxiliary platforms while Apple Silicon macOS enforces
/// `getpeereid` and `LOCAL_PEERTOKEN` verification.
#[cfg(not(target_os = "macos"))]
pub fn verify_peer_euid(_stream: &UnixStream) -> Result<(), String> {
    Err("peer UID and LOCAL_PEERTOKEN verification requires macOS".into())
}

/// macOS `<sys/proc_info.h>` `struct proc_bsdinfo` returned by `proc_pidinfo(PROC_PIDTBSDINFO)`.
#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct ProcBsdInfo {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: u32,
    pbi_gid: u32,
    pbi_ruid: u32,
    pbi_rgid: u32,
    pbi_svuid: u32,
    pbi_svgid: u32,
    rfu_1: u32,
    pbi_comm: [u8; MACOS_MAXCOMLEN],
    pbi_name: [u8; 2 * MACOS_MAXCOMLEN],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    pbi_start_tvsec: u64,
    pbi_start_tvusec: u64,
}

#[cfg(target_os = "macos")]
const _: () = assert!(std::mem::size_of::<ProcBsdInfo>() == EXPECTED_PROC_BSDINFO_BYTES);

/// Queries the connecting Unix domain socket peer's PID via macOS `getsockopt(SOL_LOCAL, LOCAL_PEERPID)`.
///
/// Safety invariants: `stream.as_raw_fd()` is a live Unix socket descriptor owned by `stream`,
/// `peer_pid` is a valid writable `c_int`, and `len` is initialized to `size_of::<c_int>()`.
#[cfg(target_os = "macos")]
fn query_peer_pid(stream: &UnixStream) -> Option<u32> {
    unsafe extern "C" {
        fn getsockopt(
            socket: c_int,
            level: c_int,
            option_name: c_int,
            option_value: *mut c_void,
            option_len: *mut u32,
        ) -> c_int;
    }
    let mut peer_pid: c_int = 0;
    let mut len = u32::try_from(std::mem::size_of::<c_int>()).ok()?;
    let rc = unsafe {
        getsockopt(
            stream.as_raw_fd(),
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&mut peer_pid as *mut c_int).cast::<c_void>(),
            &mut len,
        )
    };
    if rc != 0 || usize::try_from(len).ok() != Some(std::mem::size_of::<c_int>()) || peer_pid <= 0 {
        return None;
    }
    u32::try_from(peer_pid).ok()
}

/// Queries `(ppid, Option<controlling_tty_dev>)` for `pid` via macOS `proc_pidinfo(PROC_PIDTBSDINFO)`.
///
/// Safety invariants: `ProcBsdInfo` is a `#[repr(C)]` POD struct matching `<sys/proc_info.h>`
/// whose compile-time size equals `EXPECTED_PROC_BSDINFO_BYTES` (136 bytes).
#[cfg(target_os = "macos")]
fn query_process_bsd_info(pid: u32) -> Option<(u32, Option<u32>)> {
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;
    }
    let pid_i32 = c_int::try_from(pid).ok()?;
    if pid_i32 <= 0 {
        return None;
    }
    let mut info: ProcBsdInfo = unsafe { std::mem::zeroed() };
    let buf_size = c_int::try_from(std::mem::size_of::<ProcBsdInfo>()).ok()?;
    let written = unsafe {
        proc_pidinfo(
            pid_i32,
            PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut ProcBsdInfo).cast::<c_void>(),
            buf_size,
        )
    };
    if written != buf_size {
        return None;
    }
    let tdev = (info.e_tdev != 0 && info.e_tdev != u32::MAX).then_some(info.e_tdev);
    Some((info.pbi_ppid, tdev))
}

/// Classifies whether an accepted `UnixStream` originates from inside an active OwO Mux PTY and
/// resolves its owning `SessionId`, failing closed (`ControlPeerOrigin::Unverified`) on errors.
#[cfg(target_os = "macos")]
fn classify_stream_peer_origin(
    stream: &UnixStream,
    pty_sessions: &PtySessionPidProvider,
) -> (ControlPeerOrigin, Option<SessionId>) {
    let Some(peer_pid) = query_peer_pid(stream) else {
        return (ControlPeerOrigin::Unverified, None);
    };
    let Some(snapshot) = pty_sessions() else {
        return (ControlPeerOrigin::Unverified, None);
    };
    let Some((_, peer_tdev)) = query_process_bsd_info(peer_pid) else {
        return (ControlPeerOrigin::Unverified, None);
    };
    let mut tdev_to_root_pid: HashMap<u32, u32> = HashMap::new();
    for &root_pid in snapshot.session_by_root_pid.keys() {
        if let Some((_, Some(tdev))) = query_process_bsd_info(root_pid) {
            tdev_to_root_pid.entry(tdev).or_insert(root_pid);
        }
    }
    for &root_pid in &snapshot.root_pids {
        if let Some((_, Some(tdev))) = query_process_bsd_info(root_pid) {
            tdev_to_root_pid.entry(tdev).or_insert(root_pid);
        }
    }
    classify_peer_origin_with_session(peer_pid, peer_tdev, &snapshot, &tdev_to_root_pid, |pid| {
        query_process_bsd_info(pid).map(|(ppid, _)| ppid)
    })
}

/// Non-macOS stub failing closed (`ControlPeerOrigin::Unverified`) on auxiliary platforms while macOS enforces `LOCAL_PEERPID`.
#[cfg(not(target_os = "macos"))]
fn classify_stream_peer_origin(
    _stream: &UnixStream,
    _pty_sessions: &PtySessionPidProvider,
) -> (ControlPeerOrigin, Option<SessionId>) {
    (ControlPeerOrigin::Unverified, None)
}

/// Serves a single bounded `"health"` or `"ping"` request on the overflow pool while rejecting tool dispatches as busy.
fn handle_health_overflow_stream(
    stream: UnixStream,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
) {
    if stream.set_read_timeout(Some(HEALTH_PROBE_TIMEOUT)).is_err()
        || stream
            .set_write_timeout(Some(HEALTH_PROBE_TIMEOUT))
            .is_err()
    {
        return;
    }
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    match read_bounded_line_raw(&mut reader, MAX_CONTROL_MESSAGE_BYTES, false) {
        Ok(Some(line)) if !line.trim().is_empty() => {
            let response = handle_control_socket_line_with_health_origin_and_session(
                &line,
                policy,
                peer_origin,
                None,
                || {
                    heartbeat
                        .snapshot_now(std::process::id(), &socket_path, policy.allow_orchestrate)
                        .to_json()
                },
                |_cmd| {
                    Err(ControlError::Io {
                        context: "control socket busy".into(),
                        message: "too many concurrent clients".into(),
                    })
                },
            );
            let _ = writeln!(writer, "{response}");
            let _ = writer.flush();
        }
        Err(ReadLineError::Parse(msg)) => {
            let err_line = jsonrpc_error_line(JsonValue::Null, JSONRPC_PARSE_ERROR, &msg);
            let _ = writeln!(writer, "{err_line}");
            let _ = writer.flush();
        }
        _ => {}
    }
}

/// RAII non-blocking self-pipe waking `poll(2)` immediately when `StageRectHub` pushes a snapshot.
#[cfg(target_os = "macos")]
struct StageWakePipe {
    /// Non-blocking read descriptor watched by `poll(2)`.
    read_fd: c_int,
    /// Non-blocking write descriptor poked by `StageRectHub` on state change.
    write_fd: c_int,
}

#[cfg(target_os = "macos")]
impl StageWakePipe {
    /// Creates a non-blocking Unix pipe pair for zero-polling event wakeups.
    fn new() -> io::Result<Self> {
        const F_GETFL: c_int = 3;
        const F_SETFL: c_int = 4;
        const O_NONBLOCK: c_int = 0x0004;
        unsafe extern "C" {
            fn pipe(fildes: *mut c_int) -> c_int;
            fn fcntl(fildes: c_int, cmd: c_int, ...) -> c_int;
            fn close(fildes: c_int) -> c_int;
        }
        let mut fds = [-1 as c_int; 2];
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        for &fd in &fds {
            let flags = unsafe { fcntl(fd, F_GETFL) };
            if flags < 0 || unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } < 0 {
                let err = io::Error::last_os_error();
                let _ = unsafe { close(fds[0]) };
                let _ = unsafe { close(fds[1]) };
                return Err(err);
            }
        }
        Ok(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    /// Drains all queued wake bytes from `read_fd` without blocking.
    fn drain(&self) {
        unsafe extern "C" {
            fn read(fildes: c_int, buf: *mut c_void, nbyte: usize) -> isize;
        }
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { read(self.read_fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for StageWakePipe {
    fn drop(&mut self) {
        unsafe extern "C" {
            fn close(fildes: c_int) -> c_int;
        }
        let _ = unsafe { close(self.read_fd) };
        let _ = unsafe { close(self.write_fd) };
    }
}

/// Streams initial + change-only `StageRectSnapshot` NDJSON lines at 0% idle CPU using `poll(2)` + self-pipe.
#[cfg(target_os = "macos")]
fn handle_watch_stage_stream(
    writer: &mut UnixStream,
    response_id: JsonValue,
    session_id: SessionId,
    stage_hub: Option<Arc<StageRectHub>>,
    shutdown: Arc<AtomicBool>,
) {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }
    const POLLIN: c_short = 0x0001;
    const POLLERR: c_short = 0x0008;
    const POLLHUP: c_short = 0x0010;
    const POLLNVAL: c_short = 0x0020;
    const MSG_PEEK: c_int = 0x2;
    const MSG_DONTWAIT: c_int = 0x80;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: c_uint, timeout: c_int) -> c_int;
        fn recv(socket: c_int, buffer: *mut c_void, length: usize, flags: c_int) -> isize;
    }

    let Some(hub) = stage_hub else {
        let err = ControlError::ExecutionFailed("stage watcher is unavailable".into());
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };

    let Ok(wake_pipe) = StageWakePipe::new() else {
        let err = ControlError::ExecutionFailed("failed to allocate stage watcher pipe".into());
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };

    let Some((subscription, initial)) = hub.subscribe(session_id, Some(wake_pipe.write_fd)) else {
        let err = ControlError::Core(CoreError::UnknownSession(session_id));
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };

    if writeln!(writer, "{}", initial.to_json().to_json_string()).is_err()
        || writer.flush().is_err()
    {
        return;
    }

    let sock_fd = writer.as_raw_fd();
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let mut fds = [
            PollFd {
                fd: sock_fd,
                events: POLLIN | POLLHUP,
                revents: 0,
            },
            PollFd {
                fd: wake_pipe.read_fd,
                events: POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        if (fds[1].revents & POLLIN) != 0 {
            wake_pipe.drain();
            loop {
                match subscription.try_recv() {
                    Ok(Some(snapshot)) => {
                        if writeln!(writer, "{}", snapshot.to_json().to_json_string()).is_err()
                            || writer.flush().is_err()
                        {
                            return;
                        }
                    }
                    Ok(None) | Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => break,
                }
            }
        }

        if (fds[0].revents & (POLLHUP | POLLERR | POLLNVAL)) != 0 {
            break;
        }
        if (fds[0].revents & POLLIN) != 0 {
            let mut peek_byte: u8 = 0;
            let peeked = unsafe {
                recv(
                    sock_fd,
                    (&mut peek_byte as *mut u8).cast::<c_void>(),
                    1,
                    MSG_PEEK | MSG_DONTWAIT,
                )
            };
            if peeked == 0 {
                break;
            }
            if peeked < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != ErrorKind::WouldBlock && err.kind() != ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }
}

/// Non-macOS fallback `watch-stage` handler blocking directly on the subscription channel.
#[cfg(not(target_os = "macos"))]
fn handle_watch_stage_stream(
    writer: &mut UnixStream,
    response_id: JsonValue,
    session_id: SessionId,
    stage_hub: Option<Arc<StageRectHub>>,
    shutdown: Arc<AtomicBool>,
) {
    let Some(hub) = stage_hub else {
        let err = ControlError::ExecutionFailed("stage watcher is unavailable".into());
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };
    let Some((subscription, initial)) = hub.subscribe(session_id, None) else {
        let err = ControlError::Core(CoreError::UnknownSession(session_id));
        let line = jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
        let _ = writeln!(writer, "{line}");
        let _ = writer.flush();
        return;
    };
    if writeln!(writer, "{}", initial.to_json().to_json_string()).is_err()
        || writer.flush().is_err()
    {
        return;
    }
    while !shutdown.load(Ordering::SeqCst) {
        let Some(snapshot) = subscription.recv() else {
            break;
        };
        if writeln!(writer, "{}", snapshot.to_json().to_json_string()).is_err()
            || writer.flush().is_err()
        {
            break;
        }
    }
}

/// Serves line-delimited JSON-RPC control, health, and streaming `watch-stage` requests on a general-pool client socket until EOF, error, or I/O timeout.
#[allow(clippy::too_many_arguments)]
fn handle_client_stream(
    stream: UnixStream,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
    stage_hub: Option<Arc<StageRectHub>>,
    approvals: Arc<Mutex<McpApprovalQueue>>,
    on_card_staged: Option<ApprovalStagedCallback>,
    shutdown: Arc<AtomicBool>,
    dispatcher: DispatchFn,
) {
    if let Err(err) = stream.set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
        eprintln!("owo-mux control client set_read_timeout failed: {err}");
        return;
    }
    if let Err(err) = stream.set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
        eprintln!("owo-mux control client set_write_timeout failed: {err}");
        return;
    }

    let mut writer = match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(err) => {
            eprintln!("owo-mux control client try_clone failed: {err}");
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    loop {
        match read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES) {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                if let Some(watch_result) = parse_control_watch_stage_request(&line) {
                    match watch_result {
                        Ok((response_id, session_id)) => {
                            handle_watch_stage_stream(
                                &mut writer,
                                response_id,
                                session_id,
                                stage_hub,
                                shutdown,
                            );
                        }
                        Err((error_id, err)) => {
                            let err_line =
                                jsonrpc_error_line(error_id, err.jsonrpc_code(), &err.to_string());
                            let _ = writeln!(writer, "{err_line}");
                            let _ = writer.flush();
                        }
                    }
                    break;
                }
                let response = handle_control_socket_line_with_approvals(
                    &line,
                    policy,
                    peer_origin,
                    peer_session_id,
                    &approvals,
                    |card| {
                        if let Some(callback) = &on_card_staged {
                            callback(card);
                        }
                    },
                    || {
                        heartbeat
                            .snapshot_now(
                                std::process::id(),
                                &socket_path,
                                policy.allow_orchestrate,
                            )
                            .to_json()
                    },
                    |cmd| dispatcher(cmd),
                );
                if writeln!(writer, "{response}").is_err() || writer.flush().is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(err @ ControlError::ParseError(_)) => {
                let err_line =
                    jsonrpc_error_line(JsonValue::Null, err.jsonrpc_code(), &err.to_string());
                if writeln!(writer, "{err_line}").is_err() || writer.flush().is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Real `ControlServer` adapter proxying validated commands to the running GPUI app over `control.sock`.
#[derive(Debug, Clone)]
pub struct UnixControlClient {
    /// Filesystem path of the target `control.sock` Unix domain socket.
    socket_path: PathBuf,
    /// Optional 1-release legacy fallback socket path (`~/Library/Application Support/owo-mux/control.sock`).
    fallback_socket_path: Option<PathBuf>,
}

impl UnixControlClient {
    /// Creates a `UnixControlClient` targeting `socket_path` without a legacy fallback.
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            fallback_socket_path: None,
        }
    }

    /// Creates a `UnixControlClient` probing `socket_path` first and falling back to `fallback_socket_path`
    /// only when `socket_path` is unavailable (1-release migration window).
    pub fn with_fallback(socket_path: PathBuf, fallback_socket_path: Option<PathBuf>) -> Self {
        Self {
            socket_path,
            fallback_socket_path,
        }
    }

    /// Connects to `self.socket_path`, falling back to `self.fallback_socket_path` only on `ServerUnavailable`.
    fn connect_stream(&self) -> Result<(UnixStream, &Path), ControlError> {
        let connect_one = |path: &Path| -> Result<UnixStream, ControlError> {
            verify_client_socket_safety(path)?;
            let stream =
                UnixStream::connect(path).map_err(|err| ControlError::ServerUnavailable {
                    path: path.to_path_buf(),
                    message: err.to_string(),
                })?;
            verify_peer_euid(&stream).map_err(|reason| ControlError::UnsafeSocketPath {
                path: path.to_path_buf(),
                reason,
            })?;
            Ok(stream)
        };

        match connect_one(&self.socket_path) {
            Ok(stream) => Ok((stream, self.socket_path.as_path())),
            Err(primary_err @ ControlError::ServerUnavailable { .. }) => {
                let Some(fallback) = self.fallback_socket_path.as_deref() else {
                    return Err(primary_err);
                };
                if fs::symlink_metadata(fallback).is_err() {
                    return Err(primary_err);
                }
                match connect_one(fallback) {
                    Ok(stream) => Ok((stream, fallback)),
                    Err(ControlError::ServerUnavailable { .. }) => Err(primary_err),
                    Err(err) => Err(err),
                }
            }
            Err(err) => Err(err),
        }
    }

    /// Probes the live `control.sock` listener's `tools/list` to check whether this peer (verified via
    /// kernel `LOCAL_PEERPID`, such as an OwO Helper PTY) is authorized to stage orchestrate tools.
    /// Fails closed (`false`) if the socket is unavailable or does not advertise `owo_mux_create_session`.
    pub fn probe_server_stages_orchestrate(&self) -> bool {
        let Ok((mut stream, _)) = self.connect_stream() else {
            return false;
        };
        if stream.set_read_timeout(Some(HEALTH_PROBE_TIMEOUT)).is_err()
            || stream
                .set_write_timeout(Some(HEALTH_PROBE_TIMEOUT))
                .is_err()
        {
            return false;
        }
        let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        if writeln!(stream, "{request}").is_err() || stream.flush().is_err() {
            return false;
        }
        let mut reader = BufReader::new(stream);
        let Ok(Some(line)) = read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES) else {
            return false;
        };
        let Ok(parsed) = parse_json(line.trim()) else {
            return false;
        };
        parsed
            .get("result")
            .and_then(|res| res.get("tools"))
            .and_then(JsonValue::as_array)
            .is_some_and(|tools| {
                tools.iter().any(|tool| {
                    tool.get("name").and_then(JsonValue::as_str) == Some("owo_mux_create_session")
                })
            })
    }

    /// Executes a validated `ControlCommand` over the native `ctl/call` CLI channel on `control.sock`.
    pub fn execute_ctl(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        if let ControlCommand::CaptureScreenshot {
            window,
            open,
            output,
        } = command
        {
            return self.execute_client_screenshot(window, open, output, true);
        }
        self.send_command_with(command, encode_control_ctl_request)
    }

    /// Captures a target OwO Mux window PNG, preferring in-process macOS Metal capture over `control.sock`
    /// when `OWO_MUX_SCREENCAPTURE_BIN` is unset and falling back to `screencapture` only when overridden
    /// or when in-process capture is unavailable (`RULE-027`).
    fn execute_client_screenshot(
        &mut self,
        window: ScreenshotWindow,
        open: bool,
        output: Option<String>,
        use_ctl_channel: bool,
    ) -> Result<JsonValue, ControlError> {
        let encode: fn(i64, &ControlCommand) -> String = if use_ctl_channel {
            encode_control_ctl_request
        } else {
            encode_control_socket_request
        };

        let screencapture_override =
            std::env::var_os(SCREENCAPTURE_BIN_ENV).filter(|val| !val.is_empty());

        if screencapture_override.is_none() {
            let server_output = match output.as_deref() {
                Some(raw) => Some(resolve_client_screenshot_output_for_server(window, raw)?),
                None => None,
            };
            match self.send_command_with(
                ControlCommand::CaptureScreenshot {
                    window,
                    open,
                    output: server_output,
                },
                encode,
            ) {
                Ok(payload) => return Ok(payload),
                Err(err) if !should_fallback_to_screencapture(&err) => return Err(err),
                Err(_) => {}
            }
        }

        if !use_ctl_channel {
            let health = probe_control_socket_health_with_fallback(
                &self.socket_path,
                self.fallback_socket_path.as_deref(),
            );
            match health.status {
                HealthStatus::Ok | HealthStatus::UiStalled
                    if health.allow_orchestrate == Some(true) => {}
                HealthStatus::Ok | HealthStatus::UiStalled | HealthStatus::Disabled => {
                    McpPolicy::default().authorize_tool_name("capture_screenshot")?;
                }
                HealthStatus::NotRunning | HealthStatus::Error => {
                    let _ = self.send_command_with(ControlCommand::GetState, encode)?;
                    McpPolicy::default().authorize_tool_name("capture_screenshot")?;
                }
            }
        }

        let initial_state = self.send_command_with(ControlCommand::GetState, encode)?;
        let mut window_id = extract_window_id_from_payload(&initial_state, window);

        if window_id.is_none() && window == ScreenshotWindow::Settings {
            if !open {
                return Err(ControlError::ExecutionFailed(
                    "Settings is not open; pass `--open` (or `open: true`) or run `owo-mux ctl ui settings open` first".into(),
                ));
            }
            let nav_payload = self.send_command_with(
                ControlCommand::NavigateUi {
                    target: UiNavigationTarget::Settings {
                        open: true,
                        tab: None,
                    },
                },
                encode,
            )?;
            window_id = extract_window_id_from_payload(&nav_payload, window);
            for _ in 0..SETTINGS_WINDOW_ID_POLL_ATTEMPTS {
                if window_id.is_some() {
                    break;
                }
                thread::sleep(SETTINGS_WINDOW_ID_POLL_DELAY);
                let polled = self.send_command_with(ControlCommand::GetState, encode)?;
                window_id = extract_window_id_from_payload(&polled, window);
            }
        }

        let target_window_id = window_id.ok_or_else(|| {
            ControlError::ExecutionFailed(format!(
                "macOS CGWindowID for `{}` window is unavailable",
                window.as_str()
            ))
        })?;

        let resolved = plan_screenshot_output_path(window, output.as_deref())?;
        prepare_screenshot_parent_dir(&resolved)?;
        let output_path = resolved.path;
        let screencapture_bin = screencapture_override
            .map_or_else(|| PathBuf::from(DEFAULT_SCREENCAPTURE_BIN), PathBuf::from);

        let command_output = Command::new(&screencapture_bin)
            .arg("-l")
            .arg(target_window_id.to_string())
            .arg("-x")
            .arg("-o")
            .arg(&output_path)
            .output()
            .map_err(|err| ControlError::Io {
                context: format!("run {}", screencapture_bin.display()),
                message: err.to_string(),
            })?;

        if !command_output.status.success() {
            let stderr_text = String::from_utf8_lossy(&command_output.stderr)
                .trim()
                .to_string();
            let detail = if stderr_text.is_empty() {
                format!("screencapture exited with status {}", command_output.status)
            } else {
                format!("screencapture failed: {stderr_text}")
            };
            return Err(ControlError::ExecutionFailed(format!(
                "{detail}. {SCREEN_RECORDING_TCC_HINT}"
            )));
        }

        let bytes = validate_captured_png(&output_path)?;
        let mut out = BTreeMap::new();
        out.insert("window".into(), JsonValue::String(window.as_str().into()));
        out.insert(
            "window_id".into(),
            JsonValue::Integer(i64::from(target_window_id)),
        );
        out.insert(
            "path".into(),
            JsonValue::String(output_path.display().to_string()),
        );
        out.insert(
            "bytes".into(),
            JsonValue::Integer(i64::try_from(bytes).unwrap_or(i64::MAX)),
        );
        Ok(JsonValue::Object(out))
    }

    /// Sends one encoded JSON-RPC 2.0 request over `control.sock` and decodes its typed result (`RULE-027`).
    fn send_command_with(
        &mut self,
        command: ControlCommand,
        encode: fn(i64, &ControlCommand) -> String,
    ) -> Result<JsonValue, ControlError> {
        let tool_name = command.tool_name();
        let tier = command.tier();
        let request_line = encode(SOCKET_CLIENT_REQUEST_ID, &command);

        let (mut stream, connected_path) = self.connect_stream()?;
        stream
            .set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set control client read timeout".into(),
                message: err.to_string(),
            })?;
        stream
            .set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set control client write timeout".into(),
                message: err.to_string(),
            })?;

        writeln!(stream, "{request_line}").map_err(|err| ControlError::Io {
            context: "write control socket request".into(),
            message: err.to_string(),
        })?;
        stream.flush().map_err(|err| ControlError::Io {
            context: "flush control socket request".into(),
            message: err.to_string(),
        })?;

        let mut reader = BufReader::new(stream);
        let Some(response_line) = read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)? else {
            return Err(ControlError::ServerUnavailable {
                path: connected_path.to_path_buf(),
                message: "control socket closed before replying".into(),
            });
        };

        decode_control_socket_response(SOCKET_CLIENT_REQUEST_ID, tool_name, tier, &response_line)
    }

    /// Subscribes to `ctl/watch_stage` over `control.sock` and writes each NDJSON `StageRectSnapshot`
    /// line immediately to `writer` until the session closes or the stream terminates.
    pub fn watch_stage_to_writer<W: Write>(
        &self,
        session_id: SessionId,
        writer: &mut W,
    ) -> Result<(), ControlError> {
        let request_line = encode_control_watch_stage_request(SOCKET_CLIENT_REQUEST_ID, session_id);

        let (mut stream, connected_path) = self.connect_stream()?;
        stream
            .set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set watch-stage initial read timeout".into(),
                message: err.to_string(),
            })?;
        stream
            .set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT))
            .map_err(|err| ControlError::Io {
                context: "set watch-stage write timeout".into(),
                message: err.to_string(),
            })?;

        writeln!(stream, "{request_line}").map_err(|err| ControlError::Io {
            context: "write watch-stage request".into(),
            message: err.to_string(),
        })?;
        stream.flush().map_err(|err| ControlError::Io {
            context: "flush watch-stage request".into(),
            message: err.to_string(),
        })?;

        let mut reader = BufReader::new(stream);
        let Some(first_line) = read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)? else {
            return Err(ControlError::ServerUnavailable {
                path: connected_path.to_path_buf(),
                message: "control socket closed before emitting initial stage snapshot".into(),
            });
        };
        let parsed_first = parse_json(&first_line)?;
        if parsed_first.get("error").is_some()
            && parsed_first.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0")
        {
            let _ = decode_control_socket_response(
                SOCKET_CLIENT_REQUEST_ID,
                "watch_stage",
                owo_mux_core::CapabilityTier::Read,
                &first_line,
            )?;
        }
        if let Err(err) = writeln!(writer, "{first_line}").and_then(|()| writer.flush()) {
            if err.kind() == ErrorKind::BrokenPipe {
                return Ok(());
            }
            return Err(ControlError::Io {
                context: "write initial watch-stage snapshot".into(),
                message: err.to_string(),
            });
        }

        reader
            .get_ref()
            .set_read_timeout(None)
            .map_err(|err| ControlError::Io {
                context: "clear watch-stage stream read timeout".into(),
                message: err.to_string(),
            })?;

        loop {
            match read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)? {
                Some(line) if !line.trim().is_empty() => {
                    if let Err(err) = writeln!(writer, "{line}").and_then(|()| writer.flush()) {
                        if err.kind() == ErrorKind::BrokenPipe {
                            return Ok(());
                        }
                        return Err(ControlError::Io {
                            context: "write watch-stage snapshot".into(),
                            message: err.to_string(),
                        });
                    }
                }
                Some(_) => continue,
                None => return Ok(()),
            }
        }
    }
}

/// Validates that `meta` describes a direct, non-symlink Unix socket with no group/other permission bits set.
fn validate_socket_metadata(socket_path: &Path, meta: &fs::Metadata) -> Result<(), ControlError> {
    let file_type = meta.file_type();
    if file_type.is_symlink() || !file_type.is_socket() {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: "target control path is not a direct Unix domain socket".into(),
        });
    }
    let mode = meta.permissions().mode();
    if (mode & GROUP_AND_OTHER_BITS) != 0 {
        return Err(ControlError::UnsafeSocketPath {
            path: socket_path.to_path_buf(),
            reason: format!(
                "refusing to connect to socket with non-user permissions 0o{:03o} (expected 0o{CONTROL_SOCKET_MODE:03o})",
                mode & 0o777
            ),
        });
    }
    Ok(())
}

/// Stats `socket_path` without following symlinks and verifies user-only socket permissions before a client connects.
fn verify_client_socket_safety(socket_path: &Path) -> Result<(), ControlError> {
    let meta =
        fs::symlink_metadata(socket_path).map_err(|err| ControlError::ServerUnavailable {
            path: socket_path.to_path_buf(),
            message: err.to_string(),
        })?;
    validate_socket_metadata(socket_path, &meta)
}

/// Probes the OwO Mux desktop app's non-blocking `"health"` endpoint over `socket_path`
/// using the default tight timeout (`HEALTH_PROBE_TIMEOUT`) (`PROG-012`, `PROG-013`).
pub fn probe_control_socket_health(socket_path: &Path) -> HealthReport {
    probe_control_socket_health_with_timeout(socket_path, HEALTH_PROBE_TIMEOUT)
}

/// Probes the OwO Mux desktop app's non-blocking `"health"` endpoint over `socket_path`
/// with an explicit read/write `timeout`, never panicking or hanging (`PROG-012`, `PROG-013`).
pub fn probe_control_socket_health_with_timeout(
    socket_path: &Path,
    timeout: Duration,
) -> HealthReport {
    let path_display = socket_path.display().to_string();
    if let Err(err) = validate_unix_socket_path(socket_path) {
        return HealthReport::with_detail(HealthStatus::Error, path_display, err.to_string());
    }

    let meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return HealthReport::with_detail(
                HealthStatus::NotRunning,
                path_display,
                format!("control socket not found ({err})"),
            );
        }
        Err(err) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                format!("failed to inspect control socket: {err}"),
            );
        }
    };
    if let Err(err) = validate_socket_metadata(socket_path, &meta) {
        return HealthReport::with_detail(HealthStatus::Error, path_display, err.to_string());
    }

    let mut stream = match UnixStream::connect(socket_path) {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::NotFound
            ) =>
        {
            return HealthReport::with_detail(
                HealthStatus::NotRunning,
                path_display,
                format!("control socket is not accepting connections ({err})"),
            );
        }
        Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            return HealthReport::with_detail(
                HealthStatus::UiStalled,
                path_display,
                format!("timed out connecting to control socket ({err})"),
            );
        }
        Err(err) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                format!("failed to connect to control socket: {err}"),
            );
        }
    };
    if let Err(err) = verify_peer_euid(&stream) {
        return HealthReport::with_detail(HealthStatus::Error, path_display, err);
    }

    if let Err(err) = stream.set_read_timeout(Some(timeout)) {
        return HealthReport::with_detail(
            HealthStatus::Error,
            path_display,
            format!("failed to configure health probe read timeout: {err}"),
        );
    }
    if let Err(err) = stream.set_write_timeout(Some(timeout)) {
        return HealthReport::with_detail(
            HealthStatus::Error,
            path_display,
            format!("failed to configure health probe write timeout: {err}"),
        );
    }

    let request_line = encode_control_health_request(SOCKET_CLIENT_REQUEST_ID);
    if let Err(err) = writeln!(stream, "{request_line}").and_then(|()| stream.flush()) {
        if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
            return HealthReport::with_detail(
                HealthStatus::UiStalled,
                path_display,
                format!("timed out sending health probe ({err})"),
            );
        }
        return HealthReport::with_detail(
            HealthStatus::Error,
            path_display,
            format!("failed to write health probe request: {err}"),
        );
    }

    let mut reader = BufReader::new(stream);
    let response_line = match read_bounded_line_raw(&mut reader, MAX_CONTROL_MESSAGE_BYTES, false) {
        Ok(Some(line)) => line,
        Ok(None) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                "control socket closed before replying to health probe".into(),
            );
        }
        Err(ReadLineError::Io(err))
            if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
        {
            return HealthReport::with_detail(
                HealthStatus::UiStalled,
                path_display,
                format!("timed out waiting for health probe response ({err})"),
            );
        }
        Err(ReadLineError::Io(err)) => {
            return HealthReport::with_detail(
                HealthStatus::Error,
                path_display,
                format!("failed to read health probe response: {err}"),
            );
        }
        Err(ReadLineError::Parse(msg)) => {
            return HealthReport::with_detail(HealthStatus::Error, path_display, msg);
        }
    };

    match decode_control_health_response(SOCKET_CLIENT_REQUEST_ID, &response_line) {
        Ok(report) => report,
        Err(ControlError::MethodNotFound(msg)) => {
            HealthReport::with_detail(HealthStatus::Disabled, path_display, msg)
        }
        Err(err) => HealthReport::with_detail(HealthStatus::Error, path_display, err.to_string()),
    }
}

/// Probes `primary` first, falling back for 1 release to `fallback` only when `primary` is `NotRunning`
/// and `fallback` exists and is not `NotRunning`.
pub fn probe_control_socket_health_with_fallback(
    primary: &Path,
    fallback: Option<&Path>,
) -> HealthReport {
    let primary_report = probe_control_socket_health(primary);
    if primary_report.status == HealthStatus::NotRunning
        && let Some(legacy) = fallback
        && fs::symlink_metadata(legacy).is_ok()
    {
        let legacy_report = probe_control_socket_health(legacy);
        if legacy_report.status != HealthStatus::NotRunning {
            return legacy_report;
        }
    }
    primary_report
}

/// Resolves the target control socket path and runs `owo-mux health`, always returning a
/// structured `HealthReport` suitable for machine-readable JSON output (`PROG-012`, `PROG-013`).
pub fn run_health_cli(socket_path_override: Option<PathBuf>) -> HealthReport {
    let (socket_path, fallback_path) = match socket_path_override {
        Some(override_path) => {
            match McpConfig::default().resolve_socket_path_with_fallback(Some(&override_path)) {
                Ok(paths) => paths,
                Err(err) => {
                    return HealthReport::with_detail(
                        HealthStatus::Error,
                        override_path.display().to_string(),
                        err.to_string(),
                    );
                }
            }
        }
        None => {
            let config = match McpConfig::load_default() {
                Ok(config) => config,
                Err(err) => {
                    return HealthReport::with_detail(
                        HealthStatus::Error,
                        DEFAULT_CONTROL_SOCKET_RELATIVE_PATH.into(),
                        err.to_string(),
                    );
                }
            };
            let home_missing = std::env::var("HOME")
                .map(|home| home.trim().is_empty())
                .unwrap_or(true);
            if config.socket_path.is_none() && home_missing {
                return HealthReport::with_detail(
                    HealthStatus::Disabled,
                    DEFAULT_CONTROL_SOCKET_RELATIVE_PATH.into(),
                    "control socket is not configured (HOME is unset and no --socket or [mcp].socket_path was provided)"
                        .into(),
                );
            }
            match config.resolve_socket_path_with_fallback(None) {
                Ok(paths) => paths,
                Err(err) => {
                    let display = config.socket_path.as_ref().map_or_else(
                        || DEFAULT_CONTROL_SOCKET_RELATIVE_PATH.to_string(),
                        |path| path.display().to_string(),
                    );
                    return HealthReport::with_detail(
                        HealthStatus::Error,
                        display,
                        err.to_string(),
                    );
                }
            }
        }
    };

    probe_control_socket_health_with_fallback(&socket_path, fallback_path.as_deref())
}

impl ControlServer for UnixControlClient {
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        if let ControlCommand::CaptureScreenshot {
            window,
            open,
            output,
        } = command
        {
            return self.execute_client_screenshot(window, open, output, false);
        }
        self.send_command_with(command, encode_control_socket_request)
    }
}

/// Extracts `windows.main_window_id` or `windows.settings_window_id` as a positive `u32` from a `get_state` or `navigate_ui` JSON object.
fn extract_window_id_from_payload(payload: &JsonValue, window: ScreenshotWindow) -> Option<u32> {
    let field = match window {
        ScreenshotWindow::Main => "main_window_id",
        ScreenshotWindow::Settings => "settings_window_id",
    };
    let raw = payload
        .get("windows")
        .and_then(|windows| windows.get(field))
        .and_then(JsonValue::as_u64)?;
    u32::try_from(raw).ok().filter(|&id| id > 0)
}

/// Validated screenshot destination path and whether it targets the default `0o700` cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedScreenshotPath {
    /// Destination PNG file path.
    pub(crate) path: PathBuf,
    /// `true` when resolved under `~/Library/Caches/owo-mux/screenshots/`.
    pub(crate) is_default_dir: bool,
}

/// Returns `true` only when a server screenshot failure indicates in-process Metal capture is unavailable
/// and falling back to `/usr/sbin/screencapture` is appropriate.
fn should_fallback_to_screencapture(err: &ControlError) -> bool {
    match err {
        ControlError::Core(CoreError::BackendFailure { context, .. }) => context == "macos_capture",
        ControlError::ExecutionFailed(message) => {
            message.contains("capture_screenshot must be executed client-side")
                || message.contains("macos_capture")
        }
        _ => false,
    }
}

/// Validates an explicit client `--output` path without creating directories (`PROG-064`) and absolutizes
/// relative paths against the client's working directory before sending to the desktop server.
fn resolve_client_screenshot_output_for_server(
    window: ScreenshotWindow,
    raw_output: &str,
) -> Result<String, ControlError> {
    let planned = plan_screenshot_output_path(window, Some(raw_output))?;
    let absolute = if planned.path.is_relative() {
        std::env::current_dir()
            .map_err(|err| ControlError::Io {
                context: "resolve current directory for screenshot output".into(),
                message: err.to_string(),
            })?
            .join(&planned.path)
    } else {
        planned.path
    };
    absolute
        .into_os_string()
        .into_string()
        .map_err(|_| ControlError::InvalidParams {
            tool: "capture_screenshot".into(),
            message: "screenshot output path must be valid UTF-8".into(),
        })
}

/// Validates and resolves the destination PNG path for `capture_screenshot` without touching the filesystem (`PROG-064`).
pub(crate) fn plan_screenshot_output_path(
    window: ScreenshotWindow,
    explicit_output: Option<&str>,
) -> Result<ResolvedScreenshotPath, ControlError> {
    let mut is_default_dir = false;
    let target_path = if let Some(raw_output) = explicit_output {
        let expanded =
            expand_tilde_path(raw_output).map_err(|err| ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: err.to_string(),
            })?;
        if expanded.as_os_str().is_empty() {
            return Err(ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: "screenshot output path cannot be empty".into(),
            });
        }
        if expanded.to_string_lossy().starts_with('-') {
            return Err(ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: "screenshot output path cannot start with '-'".into(),
            });
        }
        expanded
    } else {
        is_default_dir = true;
        let filename = format!("owo-mux-{}-{}.png", window.as_str(), current_epoch_ms());
        let home = std::env::var("HOME").map_err(|_| {
            ControlError::ExecutionFailed("HOME is unset; pass `--output <path>`".into())
        })?;
        if home.trim().is_empty() {
            return Err(ControlError::ExecutionFailed(
                "HOME is empty; pass `--output <path>`".into(),
            ));
        }
        PathBuf::from(home)
            .join(DEFAULT_SCREENSHOT_RELATIVE_DIR)
            .join(filename)
    };

    if target_path.is_dir() {
        return Err(ControlError::InvalidParams {
            tool: "capture_screenshot".into(),
            message: format!(
                "screenshot output path {} is a directory, expected a PNG file path",
                target_path.display()
            ),
        });
    }

    Ok(ResolvedScreenshotPath {
        path: target_path,
        is_default_dir,
    })
}

/// Ensures the parent directory of `resolved` exists and enforces `0o700` on the default screenshot cache directory.
pub(crate) fn prepare_screenshot_parent_dir(
    resolved: &ResolvedScreenshotPath,
) -> Result<(), ControlError> {
    if let Some(parent) = resolved.path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| ControlError::Io {
            context: format!("create screenshot directory {}", parent.display()),
            message: err.to_string(),
        })?;
        #[cfg(unix)]
        if resolved.is_default_dir {
            fs::set_permissions(
                parent,
                fs::Permissions::from_mode(DEFAULT_SCREENSHOT_DIR_MODE),
            )
            .map_err(|err| ControlError::Io {
                context: format!(
                    "set 0700 permissions on screenshot directory {}",
                    parent.display()
                ),
                message: err.to_string(),
            })?;
        }
    }
    Ok(())
}

/// Atomically writes validated PNG bytes to `resolved.path` via a `0o600` sibling temp file and rename (`PROG-064`).
pub(crate) fn write_captured_png_atomically(
    resolved: &ResolvedScreenshotPath,
    png_bytes: &[u8],
) -> Result<u64, ControlError> {
    if png_bytes.len() < PNG_MAGIC_HEADER.len() || !png_bytes.starts_with(&PNG_MAGIC_HEADER) {
        return Err(ControlError::ExecutionFailed(
            "captured screenshot bytes are not a valid PNG image (missing PNG header)".into(),
        ));
    }
    prepare_screenshot_parent_dir(resolved)?;
    let parent = resolved
        .path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = resolved
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ControlError::InvalidParams {
            tool: "capture_screenshot".into(),
            message: format!(
                "screenshot output path {} has no valid filename",
                resolved.path.display()
            ),
        })?;
    let seq = SCREENSHOT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let mut open_opts = OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    open_opts.mode(SCREENSHOT_FILE_MODE);
    let mut file = open_opts.open(&tmp_path).map_err(|err| ControlError::Io {
        context: format!("create temporary screenshot {}", tmp_path.display()),
        message: err.to_string(),
    })?;

    let write_result = file.write_all(png_bytes).and_then(|()| file.flush());
    drop(file);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(ControlError::Io {
            context: format!("write temporary screenshot {}", tmp_path.display()),
            message: err.to_string(),
        });
    }
    if let Err(err) = fs::rename(&tmp_path, &resolved.path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ControlError::Io {
            context: format!(
                "rename temporary screenshot {} to {}",
                tmp_path.display(),
                resolved.path.display()
            ),
            message: err.to_string(),
        });
    }
    u64::try_from(png_bytes.len()).map_err(|_| {
        ControlError::ExecutionFailed("captured PNG byte length overflowed u64".into())
    })
}

/// Verifies that `output_path` exists, is non-empty, and starts with the 8-byte PNG magic header, returning its byte length.
fn validate_captured_png(output_path: &Path) -> Result<u64, ControlError> {
    let meta = match fs::metadata(output_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(ControlError::ExecutionFailed(format!(
                "screencapture did not create {}. {SCREEN_RECORDING_TCC_HINT}",
                output_path.display()
            )));
        }
        Err(err) => {
            return Err(ControlError::Io {
                context: format!("stat captured screenshot {}", output_path.display()),
                message: err.to_string(),
            });
        }
    };

    let file_len = meta.len();
    if file_len == 0 {
        return Err(ControlError::ExecutionFailed(format!(
            "captured screenshot {} is empty (0 bytes). {SCREEN_RECORDING_TCC_HINT}",
            output_path.display()
        )));
    }

    let mut file = fs::File::open(output_path).map_err(|err| ControlError::Io {
        context: format!("open captured screenshot {}", output_path.display()),
        message: err.to_string(),
    })?;
    let mut header = [0u8; 8];
    if file_len < 8 || file.read_exact(&mut header).is_err() || header != PNG_MAGIC_HEADER {
        return Err(ControlError::ExecutionFailed(format!(
            "captured file {} is not a valid PNG image (missing PNG header)",
            output_path.display()
        )));
    }
    Ok(file_len)
}

/// Resolves the target `control.sock` path and executes a validated `owo-mux ctl` command (`PROG-010`, `PROG-012`).
pub fn run_ctl_cli(
    command: ControlCommand,
    socket_path_override: Option<PathBuf>,
) -> Result<JsonValue, ControlError> {
    let (socket_path, fallback_path) = resolve_cli_socket_paths(socket_path_override)?;
    UnixControlClient::with_fallback(socket_path, fallback_path).execute_ctl(command)
}

/// Resolves the target `control.sock` path and streams NDJSON `StageRectSnapshot` lines for `owo-mux ctl session watch-stage`.
pub fn run_watch_stage_cli(
    session_id: SessionId,
    socket_path_override: Option<PathBuf>,
) -> Result<(), ControlError> {
    let (socket_path, fallback_path) = resolve_cli_socket_paths(socket_path_override)?;
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    UnixControlClient::with_fallback(socket_path, fallback_path)
        .watch_stage_to_writer(session_id, &mut handle)
}

/// Resolves `control.sock` (plus optional 1-release legacy fallback) from an explicit CLI `--socket` override or `[mcp]` config defaults.
fn resolve_cli_socket_paths(
    socket_path_override: Option<PathBuf>,
) -> Result<(PathBuf, Option<PathBuf>), ControlError> {
    match socket_path_override {
        Some(override_path) => {
            McpConfig::default().resolve_socket_path_with_fallback(Some(&override_path))
        }
        None => {
            let config = McpConfig::load_default()?;
            config.resolve_socket_path_with_fallback(None)
        }
    }
}

/// Formats a `ControlError` as a typed, machine-readable JSON error object for `owo-mux ctl` stdout (`PROG-012`, `PROG-069`).
pub fn format_ctl_error_json(err: &ControlError) -> JsonValue {
    let code = match err {
        ControlError::InvalidParams { .. } | ControlError::UnknownTool(_) => "invalid_params",
        ControlError::CapabilityDenied { .. } => "capability_denied",
        ControlError::ServerUnavailable { .. } => "server_unavailable",
        ControlError::UnsafeSocketPath { .. }
        | ControlError::SocketPathTooLong { .. }
        | ControlError::AlreadyListening { .. } => "unsafe_socket",
        ControlError::MethodNotFound(_) => "unsupported_method",
        ControlError::ParseError(_) | ControlError::InvalidRequest(_) => "parse_error",
        ControlError::Io { .. } => "io_error",
        ControlError::ExecutionFailed(_)
        | ControlError::Core(_)
        | ControlError::Artifact(_)
        | ControlError::Asset(_)
        | ControlError::Buddy(_) => "execution_failed",
    };
    build_cli_error_json(code, &err.to_string())
}

/// Formats a `CliError` as a typed, machine-readable JSON error object for `owo-mux ctl` stdout (`PROG-012`, `PROG-069`).
pub fn format_cli_error_json(err: &CliError) -> JsonValue {
    build_cli_error_json("invalid_arguments", &err.to_string())
}

/// Constructs `{"error":{"code":<code>,"message":<message>}}` (`RULE-027`).
fn build_cli_error_json(code: &str, message: &str) -> JsonValue {
    let mut inner = BTreeMap::new();
    inner.insert("code".into(), JsonValue::String(code.into()));
    inner.insert("message".into(), JsonValue::String(message.into()));
    let mut outer = BTreeMap::new();
    outer.insert("error".into(), JsonValue::Object(inner));
    JsonValue::Object(outer)
}

/// Runs the strictly opt-in `owo-mux mcp` stdio server against `control.sock`.
///
/// Validates configuration before opening any socket (`PROG-075`), keeps `orchestrate` disabled
/// fail-closed unless explicitly opted in via `--allow-orchestrate` or `[mcp] allow_orchestrate = true`,
/// and speaks newline-delimited JSON-RPC 2.0 on stdin/stdout with logs strictly on stderr (`PROG-076`).
pub fn run_mcp_stdio(
    allow_orchestrate_flag: bool,
    socket_path_override: Option<PathBuf>,
    config_path_override: Option<PathBuf>,
) -> Result<(), ControlError> {
    let policy_outcome = match &config_path_override {
        Some(path) => path
            .parent()
            .map(|dir| load_mcp_policy_from_path(&dir.join(MCP_POLICY_FILENAME)))
            .unwrap_or(McpPolicyLoadOutcome::Missing),
        None => load_default_mcp_policy(),
    };
    if let McpPolicyLoadOutcome::FailedClosed { reason } = &policy_outcome {
        eprintln!("owo-mux mcp policy failed closed to off: {reason}");
    }
    let config = match config_path_override {
        Some(path) => McpConfig::load_required_from_path(&path)?,
        None => McpConfig::load_default()?,
    };
    let mut policy = McpPolicy::from_policy_file(
        &policy_outcome,
        allow_orchestrate_flag,
        config.allow_orchestrate,
    );
    let (socket_path, fallback_path) =
        config.resolve_socket_path_with_fallback(socket_path_override.as_deref())?;
    let client = UnixControlClient::with_fallback(socket_path, fallback_path);
    if matches!(
        policy.tier,
        owo_mux_core::McpPolicyTier::Allow | owo_mux_core::McpPolicyTier::PromptUser
    ) && !policy.allow_orchestrate
        && !policy.prompt_user_staging
        && client.probe_server_stages_orchestrate()
    {
        policy.prompt_user_staging = true;
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();

    run_mcp_io(reader, writer, policy, client)
}

/// Runs the newline-delimited MCP JSON-RPC 2.0 loop over arbitrary `BufRead` / `Write` streams.
pub fn run_mcp_io<R, W, S>(
    mut reader: R,
    mut writer: W,
    policy: McpPolicy,
    backend: S,
) -> Result<(), ControlError>
where
    R: BufRead,
    W: Write,
    S: ControlServer,
{
    let mut server = McpServer::with_remote_approvals(policy, backend);
    loop {
        match read_bounded_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES) {
            Ok(Some(line)) => {
                if let Some(response) = server.handle_json_line(&line) {
                    write_jsonrpc_line(&mut writer, &response)?;
                }
            }
            Ok(None) => return Ok(()),
            Err(err @ ControlError::ParseError(_)) => {
                let error_line =
                    jsonrpc_error_line(JsonValue::Null, JSONRPC_PARSE_ERROR, &err.to_string());
                write_jsonrpc_line(&mut writer, &error_line)?;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Writes a single newline-delimited JSON-RPC frame and flushes `writer`.
fn write_jsonrpc_line<W: Write>(writer: &mut W, line: &str) -> Result<(), ControlError> {
    writeln!(writer, "{line}").map_err(|err| ControlError::Io {
        context: "write MCP stdout response".into(),
        message: err.to_string(),
    })?;
    writer.flush().map_err(|err| ControlError::Io {
        context: "flush MCP stdout response".into(),
        message: err.to_string(),
    })
}

/// Internal error classification distinguishing transport I/O errors from framing/UTF-8 parse errors.
enum ReadLineError {
    /// Underlying buffered reader I/O failure or timeout.
    Io(io::Error),
    /// Line exceeded `max_bytes` or contained invalid UTF-8.
    Parse(String),
}

/// Reads a single UTF-8 line capped at `max_bytes` payload bytes (excluding trailing `\r\n` / `\n`).
///
/// When an oversized line is encountered, drains the remaining bytes up to the next `\n` so
/// subsequent lines on the stream remain frame-aligned.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, ControlError> {
    read_bounded_line_raw(reader, max_bytes, true).map_err(|err| match err {
        ReadLineError::Io(io_err) => ControlError::Io {
            context: "read JSON-RPC line".into(),
            message: io_err.to_string(),
        },
        ReadLineError::Parse(msg) => ControlError::ParseError(msg),
    })
}

/// Reads one UTF-8 line up to `max_bytes` payload bytes, optionally draining the remainder of an oversized line.
fn read_bounded_line_raw<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    drain_on_overflow: bool,
) -> Result<Option<String>, ReadLineError> {
    // Allow `max_bytes` payload + `\r\n` + 1 sentinel byte to detect overflow cleanly (`PROG-072`).
    let read_cap = max_bytes.saturating_add(MAX_EOL_BYTES).saturating_add(1);
    let limit = u64::try_from(read_cap).unwrap_or(u64::MAX);
    let mut buffer = Vec::new();
    let bytes_read = reader
        .by_ref()
        .take(limit)
        .read_until(b'\n', &mut buffer)
        .map_err(ReadLineError::Io)?;
    if bytes_read == 0 {
        return Ok(None);
    }

    let ended_with_newline = buffer.last() == Some(&b'\n');
    if ended_with_newline {
        buffer.pop();
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
    }

    if buffer.len() > max_bytes {
        if drain_on_overflow && !ended_with_newline {
            drain_until_newline(reader).map_err(ReadLineError::Io)?;
        }
        return Err(ReadLineError::Parse(format!(
            "message line exceeded maximum {max_bytes} bytes"
        )));
    }

    String::from_utf8(buffer)
        .map(Some)
        .map_err(|_| ReadLineError::Parse("message line was not valid UTF-8".into()))
}

/// Discards buffered bytes until the next `\n` or EOF so framing recovers after an oversized line.
fn drain_until_newline<R: BufRead>(reader: &mut R) -> Result<(), io::Error> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            reader.consume(pos + 1);
            return Ok(());
        }
        let len = available.len();
        reader.consume(len);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::verify_peer_euid_raw_fd;

    #[test]
    fn verify_peer_euid_raw_fd_fails_closed_on_invalid_fd() {
        assert!(verify_peer_euid_raw_fd(-1).is_err());
    }
}

#[cfg(test)]
mod screenshot_tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use owo_mux_core::{CapabilityTier, ControlError, CoreError};

    use super::{
        PNG_MAGIC_HEADER, ResolvedScreenshotPath, should_fallback_to_screencapture,
        write_captured_png_atomically,
    };

    #[test]
    fn should_fallback_to_screencapture_matches_only_unavailable_in_process_errors() {
        assert!(should_fallback_to_screencapture(&ControlError::Core(
            CoreError::backend("macos_capture", "headless Metal capture unavailable")
        )));
        assert!(should_fallback_to_screencapture(
            &ControlError::ExecutionFailed("macos_capture: CAMetalLayer missing".into())
        ));
        assert!(should_fallback_to_screencapture(
            &ControlError::ExecutionFailed(
                "capture_screenshot must be executed client-side via `owo-mux ctl screenshot`"
                    .into()
            )
        ));

        assert!(!should_fallback_to_screencapture(
            &ControlError::CapabilityDenied {
                tool: "capture_screenshot".into(),
                tier: CapabilityTier::Orchestrate,
                reason: "orchestrate disabled".into(),
            }
        ));
        assert!(!should_fallback_to_screencapture(
            &ControlError::InvalidParams {
                tool: "capture_screenshot".into(),
                message: "path starts with '-'".into(),
            }
        ));
        assert!(!should_fallback_to_screencapture(
            &ControlError::ExecutionFailed("Settings is not open; pass `--open` first".into())
        ));
    }

    #[test]
    fn write_captured_png_atomically_enforces_png_header_and_0600_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        let base =
            std::env::temp_dir().join(format!("owo-mux-atomic-png-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let rejected_dir = base.join("never-created");
        let rejected = ResolvedScreenshotPath {
            path: rejected_dir.join("bad.png"),
            is_default_dir: false,
        };
        let bad_err = match write_captured_png_atomically(&rejected, b"NOT_PNG") {
            Ok(_) => return Err("expected invalid PNG header rejection".into()),
            Err(err) => err,
        };
        assert!(bad_err.to_string().contains("PNG"), "{bad_err}");
        assert!(!rejected_dir.exists());

        let valid_dir = base.join("shots");
        let valid_path = valid_dir.join("main.png");
        let resolved = ResolvedScreenshotPath {
            path: valid_path.clone(),
            is_default_dir: false,
        };
        let mut payload = PNG_MAGIC_HEADER.to_vec();
        payload.extend_from_slice(b"PAYLOAD");
        let written = write_captured_png_atomically(&resolved, &payload)?;
        assert_eq!(written, payload.len() as u64);
        let on_disk = fs::read(&valid_path)?;
        assert_eq!(on_disk, payload);
        #[cfg(unix)]
        {
            let mode = fs::metadata(&valid_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let entries: Vec<_> = fs::read_dir(&valid_dir)?.filter_map(Result::ok).collect();
        assert_eq!(entries.len(), 1);
        let _ = fs::remove_dir_all(&base);
        Ok(())
    }
}
