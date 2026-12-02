use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use code_buddy_core::{
    ControlCommand, ControlError, ControlServer, CycleDirection,
    DEFAULT_CONTROL_SOCKET_RELATIVE_PATH, FocusTarget, HealthReport, HealthStatus, HostId,
    JSONRPC_INTERNAL_ERROR, JSONRPC_PARSE_ERROR, JsonValue, LayoutPreset,
    MAX_CONTROL_MESSAGE_BYTES, MAX_SEND_KEY_EVENTS, MAX_SEND_KEYS_BYTES, McpConfig, McpPolicy,
    McpServer, PopoverAction, RepoSlug, SessionId, SessionStatus, ThemeOverrides, ThemePreset,
    TicketId, TicketState, UiHeartbeat, decode_control_health_response,
    decode_control_socket_response, encode_control_ctl_request, encode_control_health_request,
    encode_control_socket_request, handle_control_socket_line_with_health, is_valid_agent_command,
    jsonrpc_error_line, parse_one_based_index_str, parse_panel_slot, parse_session_id_str,
    parse_session_status, parse_terminal_key_name, parse_ticket_filter, parse_ticket_state,
    validate_unix_socket_path, validate_wasm_panel_id,
};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// Strict POSIX directory permissions for the control socket's dedicated parent folder (`rwx------`).
const CONTROL_DIR_MODE: u32 = 0o700;
/// Strict POSIX file permissions for `control.sock` (`rw-------`, user-only).
const CONTROL_SOCKET_MODE: u32 = 0o600;
/// POSIX sticky-bit mask identifying shared system temp directories (such as `/tmp`) whose mode must never be modified.
const POSIX_STICKY_BIT: u32 = 0o1000;
/// POSIX group/other permission bits that must be zero on user-only sockets.
const GROUP_AND_OTHER_BITS: u32 = 0o077;
/// Maximum simultaneous general client connections accepted by `UnixControlListener` so no rogue caller can exhaust threads.
const MAX_CONCURRENT_CONTROL_CLIENTS: usize = 16;
/// Reserved overflow slots exclusively serving one-shot `"health"`/`"ping"` probes when all general
/// slots are saturated by blocked `tools/call` clients during a UI stall (`PROG-013`).
const MAX_HEALTH_OVERFLOW_CLIENTS: usize = 4;
/// Per-operation read/write timeout on `control.sock` streams so a stalled client never blocks cleanup.
const CONTROL_SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Tight read/write timeout for `code-buddy health` probes so a wedged listener can never hang the CLI (`PROG-013`).
pub const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Single-request JSON-RPC identifier sent by `UnixControlClient` over each socket round-trip.
const SOCKET_CLIENT_REQUEST_ID: i64 = 1;
/// Extra trailing framing bytes (`\r\n`) tolerated beyond `MAX_CONTROL_MESSAGE_BYTES` before stripping EOL.
const MAX_EOL_BYTES: usize = 2;

/// Typed CLI parsing errors (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// A flag requiring a value was missing its argument or followed by another flag where disallowed.
    MissingValue(&'static str),
    /// A flag or positional argument failed validation.
    InvalidValue { flag: &'static str, message: String },
    /// A subcommand group (`code-buddy ctl`, `code-buddy ctl sessions`) was invoked without a leaf action.
    MissingSubcommand(&'static str),
    /// An unrecognized argument was passed to `code-buddy`, `code-buddy mcp`, `code-buddy health`, or `code-buddy ctl`.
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

/// Parsed CLI invocation for the `code-buddy` binary.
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
    /// Probe the running Code Buddy desktop app's non-blocking health endpoint and print JSON (`PROG-012`, `PROG-013`).
    Health { socket_path: Option<PathBuf> },
    /// Execute a native local CLI control command against the running desktop app over `control.sock` (`PROG-010`, `PROG-012`).
    Ctl {
        command: ControlCommand,
        socket_path: Option<PathBuf>,
    },
    /// Print CLI usage and exit cleanly.
    Help,
}

/// Returns concise CLI usage text covering desktop launch, `mcp`, `health`, and every `ctl` subcommand.
pub fn cli_usage_text() -> &'static str {
    "Usage:
  code-buddy [--allow-orchestrate] [--socket <path>]
  code-buddy mcp [--allow-orchestrate] [--socket <path>] [--config <path>]
  code-buddy health [--socket <path>]
  code-buddy ctl [--socket <path>] <subcommand> [options]

Control Subcommands (JSON on stdout, typed error JSON + nonzero exit on failure):
  code-buddy ctl state
  code-buddy ctl activate
  code-buddy ctl quit
  code-buddy ctl sessions list [--host <id>] [--status <running|needs_attention|stopped|error>]
  code-buddy ctl sessions focus (<id> | --index <1..N>) [--no-activate]
  code-buddy ctl sessions cycle (next | prev) [--no-activate]
  code-buddy ctl sessions next-attention [--no-activate]
  code-buddy ctl sessions create [--host <id>] [--title <t>] [--cwd <dir>] [--program <p>] [--arg <a>]... [--no-activate]
  code-buddy ctl sessions close [<id>]
  code-buddy ctl send [--session <id>] [--text <str>] [--paste] [--enter] [--key <name>]...
  code-buddy ctl read [--session <id>]
  code-buddy ctl panels list
  code-buddy ctl panels toggle <sidebar|buddies|terminal|tickets|artifact>
  code-buddy ctl panels set-layout [--preset <default|focus|review>] [--sidebar <bool>] [--buddies <bool>] [--tickets <bool>] [--artifact <bool>]
  code-buddy ctl panels reset-layout
  code-buddy ctl theme set <midnight|nord|gruvbox|catppuccin|tokyo_night|monochrome_dark|slate-light|monochrome_light>
  code-buddy ctl keep-alive status
  code-buddy ctl keep-alive toggle
  code-buddy ctl keep-alive popover (open | close | toggle)
  code-buddy ctl artifact open (--url <url> | --path <path>) [--title <t>]
  code-buddy ctl artifact reload [--panel <id>]
  code-buddy ctl artifact close
  code-buddy ctl wasm register --id <id> [--title <t>] --path <wasm_dir> [--no-open]
  code-buddy ctl tickets list [--state <frontier|active|blocked|closed>] [--repo <owner/repo>]
  code-buddy ctl tickets filter (all | current-repo | frontier | active | blocked)
  code-buddy ctl tickets refresh
  code-buddy ctl tickets focus <ticket_id> [--no-activate]
  code-buddy ctl tickets dispatch <ticket_id> [--host <id>] [--agent <agy|claude|codex>]
  code-buddy ctl tickets launcher (open <ticket_id> | select-host <id> | select-agent <agent> | confirm | cancel)

Send Keys:
  Supported --key names: ctrl-<key> (e.g. ctrl-c, ctrl-d, ctrl-z), escape, tab, shift-tab,
  enter, backspace, space, up, down, left, right, home, end, page-up, page-down, insert,
  delete, f1..f12. Payload order: --text, then each --key in order, then --enter.

Options:
  --allow-orchestrate   Opt into cross-session orchestrate MCP tools (code-buddy / code-buddy mcp).
  --socket <path>       Override the 0o600 Unix control socket path (accepted anywhere after ctl).
  --config <path>       Override ~/.config/code-buddy/config.toml (mcp subcommand).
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
        "code-buddy mcp"
    } else if is_health {
        "code-buddy health"
    } else {
        "code-buddy"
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

/// Parses `code-buddy ctl ...` arguments into a validated `CliCommand::Ctl` or `CliCommand::Help`.
fn parse_ctl_args(args: Vec<String>) -> Result<CliCommand, CliError> {
    let mut socket_path: Option<PathBuf> = None;
    let mut cursor = args.into_iter();
    let subcommand =
        match consume_subcommand_token("code-buddy ctl", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };

    match subcommand.as_str() {
        "state" => parse_ctl_no_arg_command(
            "code-buddy ctl state",
            ControlCommand::GetState,
            cursor,
            socket_path,
        ),
        "activate" => parse_ctl_no_arg_command(
            "code-buddy ctl activate",
            ControlCommand::Activate,
            cursor,
            socket_path,
        ),
        "quit" => parse_ctl_no_arg_command(
            "code-buddy ctl quit",
            ControlCommand::Quit,
            cursor,
            socket_path,
        ),
        "sessions" => parse_ctl_sessions_args(cursor, socket_path),
        "send" => parse_ctl_send_args(cursor, socket_path),
        "read" => parse_ctl_read_args(cursor, socket_path),
        "panels" => parse_ctl_panels_args(cursor, socket_path),
        "theme" => parse_ctl_theme_args(cursor, socket_path),
        "keep-alive" => parse_ctl_keep_alive_args(cursor, socket_path),
        "artifact" => parse_ctl_artifact_args(cursor, socket_path),
        "wasm" => parse_ctl_wasm_args(cursor, socket_path),
        "tickets" => parse_ctl_tickets_args(cursor, socket_path),
        _ => Err(CliError::UnknownArgument {
            command: "code-buddy ctl",
            argument: subcommand,
        }),
    }
}

/// Parses zero-argument `code-buddy ctl` subcommands (such as `state`, `activate`, `quit`, `panels list`, `keep-alive status`), accepting only `--socket` and `--help`.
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

/// Parses `code-buddy ctl sessions <list|focus|cycle|next-attention|create|close> ...`.
fn parse_ctl_sessions_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl sessions", &mut cursor, &mut socket_path)? {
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
        _ => Err(CliError::UnknownArgument {
            command: "code-buddy ctl sessions",
            argument: action,
        }),
    }
}

/// Parses `code-buddy ctl sessions list [--host <id>] [--status <status>]`.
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
            command: "code-buddy ctl sessions list",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ListSessions { host_id, status },
        socket_path,
    })
}

/// Parses `code-buddy ctl sessions focus (<id> | --index <1..N>) [--no-activate]`.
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
                command: "code-buddy ctl sessions focus",
                argument: arg,
            });
        }
        if session_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "code-buddy ctl sessions focus",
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

/// Parses `code-buddy ctl sessions cycle (next | prev) [--no-activate]`.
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
                command: "code-buddy ctl sessions cycle",
                argument: arg,
            });
        }
        if direction.is_some() {
            return Err(CliError::UnknownArgument {
                command: "code-buddy ctl sessions cycle",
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

/// Parses `code-buddy ctl sessions next-attention [--no-activate]`.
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
            command: "code-buddy ctl sessions next-attention",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::FocusNextAttention { activate },
        socket_path,
    })
}

/// Parses `code-buddy ctl sessions create [--host <id>] [--title <t>] [--cwd <dir>] [--program <p>] [--arg <a>]... [--no-activate]`.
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
            command: "code-buddy ctl sessions create",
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

/// Parses `code-buddy ctl sessions close [<id>]`.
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
                command: "code-buddy ctl sessions close",
                argument: arg,
            });
        }
        if session_id.is_some() {
            return Err(CliError::UnknownArgument {
                command: "code-buddy ctl sessions close",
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

/// Parses `code-buddy ctl send [--session <id>] [--text <str>] [--paste] [--enter] [--key <name>]...`.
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
            command: "code-buddy ctl send",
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

/// Parses `code-buddy ctl read [--session <id>]`.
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
            command: "code-buddy ctl read",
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

/// Validates a coding-agent CLI command name (`agy`, `claude`, `codex`, etc.) for CLI flags and positionals (`RULE-027`).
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

/// Parses `code-buddy ctl panels <list|toggle|set-layout|reset-layout> ...`.
fn parse_ctl_panels_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl panels", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "list" => parse_ctl_no_arg_command(
            "code-buddy ctl panels list",
            ControlCommand::ListPanels,
            cursor,
            socket_path,
        ),
        "toggle" => parse_ctl_panels_toggle(cursor, socket_path),
        "set-layout" => parse_ctl_panels_set_layout(cursor, socket_path),
        "reset-layout" => parse_ctl_no_arg_command(
            "code-buddy ctl panels reset-layout",
            ControlCommand::ResetLayout,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "code-buddy ctl panels",
            argument: action,
        }),
    }
}

/// Parses `code-buddy ctl panels toggle <slot>`.
fn parse_ctl_panels_toggle(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let raw_slot = match parse_single_positional_arg(
        "code-buddy ctl panels toggle",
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

/// Parses `code-buddy ctl panels set-layout [--preset <name>] [--sidebar <bool>] [--buddies <bool>] [--tickets <bool>] [--artifact <bool>]`.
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
            command: "code-buddy ctl panels set-layout",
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

/// Parses `code-buddy ctl theme set <name>`.
fn parse_ctl_theme_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl theme", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    if action != "set" {
        return Err(CliError::UnknownArgument {
            command: "code-buddy ctl theme",
            argument: action,
        });
    }
    let raw_name = match parse_single_positional_arg(
        "code-buddy ctl theme set",
        "<name>",
        &mut cursor,
        &mut socket_path,
    )? {
        SinglePositionalScan::Help => return Ok(CliCommand::Help),
        SinglePositionalScan::Value(val) => val,
    };
    let preset = ThemePreset::parse(&raw_name).map_err(|err| CliError::InvalidValue {
        flag: "<name>",
        message: err.to_string(),
    })?;
    Ok(CliCommand::Ctl {
        command: ControlCommand::SetTheme {
            preset: Some(preset),
            overrides: ThemeOverrides::default(),
        },
        socket_path,
    })
}

/// Parses `code-buddy ctl keep-alive <status|toggle|popover> ...`.
fn parse_ctl_keep_alive_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl keep-alive", &mut cursor, &mut socket_path)?
        {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "status" => parse_ctl_no_arg_command(
            "code-buddy ctl keep-alive status",
            ControlCommand::GetKeepAliveStatus,
            cursor,
            socket_path,
        ),
        "toggle" => parse_ctl_no_arg_command(
            "code-buddy ctl keep-alive toggle",
            ControlCommand::ToggleKeepAlive,
            cursor,
            socket_path,
        ),
        "popover" => {
            let raw_action = match parse_single_positional_arg(
                "code-buddy ctl keep-alive popover",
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
            command: "code-buddy ctl keep-alive",
            argument: action,
        }),
    }
}

/// Returns `true` if `raw` begins with an `http://` or `https://` scheme prefix (case-insensitive).
fn starts_with_http_scheme(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Parses `code-buddy ctl artifact <open|reload|close> ...`.
fn parse_ctl_artifact_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl artifact", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "open" => parse_ctl_artifact_open(cursor, socket_path),
        "reload" => parse_ctl_artifact_reload(cursor, socket_path),
        "close" => parse_ctl_no_arg_command(
            "code-buddy ctl artifact close",
            ControlCommand::CloseArtifact,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "code-buddy ctl artifact",
            argument: action,
        }),
    }
}

/// Parses `code-buddy ctl artifact open (--url <url> | --path <path>) [--title <t>]`.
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
            command: "code-buddy ctl artifact open",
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

/// Parses `code-buddy ctl artifact reload [--panel <id>]`.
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
            command: "code-buddy ctl artifact reload",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ReloadPanel { panel_id },
        socket_path,
    })
}

/// Parses `code-buddy ctl wasm register --id <id> [--title <t>] --path <path> [--no-open]`.
fn parse_ctl_wasm_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl wasm", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    if action != "register" {
        return Err(CliError::UnknownArgument {
            command: "code-buddy ctl wasm",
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
            command: "code-buddy ctl wasm register",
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

/// Parses `code-buddy ctl tickets <list|filter|refresh|focus|dispatch|launcher> ...`.
fn parse_ctl_tickets_args(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action =
        match consume_subcommand_token("code-buddy ctl tickets", &mut cursor, &mut socket_path)? {
            SubcommandScan::Help => return Ok(CliCommand::Help),
            SubcommandScan::Token(token) => token,
        };
    match action.as_str() {
        "list" => parse_ctl_tickets_list(cursor, socket_path),
        "filter" => parse_ctl_tickets_filter(cursor, socket_path),
        "refresh" => parse_ctl_no_arg_command(
            "code-buddy ctl tickets refresh",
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
            command: "code-buddy ctl tickets",
            argument: action,
        }),
    }
}

/// Parses `code-buddy ctl tickets list [--state <state>] [--repo <owner/repo>]`.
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
            command: "code-buddy ctl tickets list",
            argument: arg,
        });
    }

    Ok(CliCommand::Ctl {
        command: ControlCommand::ListTickets { state, repository },
        socket_path,
    })
}

/// Parses `code-buddy ctl tickets filter (all|current-repo|frontier|active|blocked)`.
fn parse_ctl_tickets_filter(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let raw_filter = match parse_single_positional_arg(
        "code-buddy ctl tickets filter",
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

/// Parses `code-buddy ctl tickets focus <ticket_id> [--no-activate]`.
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
                command: "code-buddy ctl tickets focus",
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

/// Parses `code-buddy ctl tickets dispatch <ticket_id> [--host <id>] [--agent <agent>]`.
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
                command: "code-buddy ctl tickets dispatch",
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

/// Parses `code-buddy ctl tickets launcher (open <ticket_id> | select-host <id> | select-agent <agent> | confirm | cancel)`.
fn parse_ctl_tickets_launcher(
    mut cursor: std::vec::IntoIter<String>,
    mut socket_path: Option<PathBuf>,
) -> Result<CliCommand, CliError> {
    let action = match consume_subcommand_token(
        "code-buddy ctl tickets launcher",
        &mut cursor,
        &mut socket_path,
    )? {
        SubcommandScan::Help => return Ok(CliCommand::Help),
        SubcommandScan::Token(token) => token,
    };

    match action.as_str() {
        "open" => {
            let raw_id = match parse_single_positional_arg(
                "code-buddy ctl tickets launcher open",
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
                "code-buddy ctl tickets launcher select-host",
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
                "code-buddy ctl tickets launcher select-agent",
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
            "code-buddy ctl tickets launcher confirm",
            ControlCommand::ConfirmTicketLauncher,
            cursor,
            socket_path,
        ),
        "cancel" => parse_ctl_no_arg_command(
            "code-buddy ctl tickets launcher cancel",
            ControlCommand::CancelTicketLauncher,
            cursor,
            socket_path,
        ),
        _ => Err(CliError::UnknownArgument {
            command: "code-buddy ctl tickets launcher",
            argument: action,
        }),
    }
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

/// Parses a CLI session identifier (`<n>` or `session-<n>`) via `code_buddy_core::parse_session_id_str` (`RULE-027`).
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
type DispatchFn = Arc<dyn Fn(ControlCommand) -> Result<JsonValue, ControlError> + Send + Sync>;

/// Running `0o600` Unix domain socket server hosted by the GPUI desktop app (and integration tests).
///
/// Uses a blocking `UnixListener::accept` loop (zero idle battery wakeups), enforces server-side
/// fail-closed `McpPolicy` checks on `"tools/call"` (MCP proxy), validates the local `code-buddy ctl`
/// allowlist on `"ctl/call"`, answers `"health"` without blocking on the UI thread, and cleanly
/// unlinks its own socket file on `Drop` only when its `(dev, ino)` still matches.
pub struct UnixControlListener {
    /// Filesystem path of the bound Unix domain socket, unlinked on `Drop` if still owned.
    socket_path: PathBuf,
    /// `(st_dev, st_ino)` captured immediately after `bind()` so `Drop` never unlinks another instance's socket.
    bound_identity: (u64, u64),
    /// Atomic stop flag observed by the blocking acceptor thread during graceful shutdown.
    shutdown: Arc<AtomicBool>,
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
        let dispatch_arc: DispatchFn = Arc::new(dispatcher);
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_socket_path = Arc::new(socket_path.clone());

        let accept_thread = thread::Builder::new()
            .name("code-buddy-control-sock".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    policy,
                    thread_socket_path,
                    heartbeat,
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
            accept_thread: Some(accept_thread),
        })
    }
}

impl Drop for UnixControlListener {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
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

/// Creates or validates the parent directory of `socket_path` as a non-symlink directory, tightening dedicated directories to `0o700`.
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

    match fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(ControlError::UnsafeSocketPath {
                    path: parent.to_path_buf(),
                    reason: "control socket parent path must be a real directory, not a symlink"
                        .into(),
                });
            }
            let mode = meta.permissions().mode();
            let is_shared_sticky = (mode & POSIX_STICKY_BIT) != 0;
            let is_user_home =
                std::env::var_os("HOME").is_some_and(|home| Path::new(&home) == parent);
            // Only tighten dedicated directories to 0o700; never chmod shared sticky dirs like `/tmp` or `$HOME`.
            if !is_shared_sticky && !is_user_home {
                fs::set_permissions(parent, Permissions::from_mode(CONTROL_DIR_MODE)).map_err(
                    |err| ControlError::Io {
                        context: format!("chmod 0700 {}", parent.display()),
                        message: err.to_string(),
                    },
                )?;
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(parent).map_err(|create_err| ControlError::Io {
                context: format!("create control socket dir {}", parent.display()),
                message: create_err.to_string(),
            })?;
            fs::set_permissions(parent, Permissions::from_mode(CONTROL_DIR_MODE)).map_err(
                |perm_err| ControlError::Io {
                    context: format!("chmod 0700 {}", parent.display()),
                    message: perm_err.to_string(),
                },
            )?;
        }
        Err(err) => {
            return Err(ControlError::Io {
                context: format!("inspect control socket dir {}", parent.display()),
                message: err.to_string(),
            });
        }
    }
    Ok(())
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

/// Accepts incoming Unix socket clients until `shutdown` is signaled, routing requests across general and health-overflow pools.
#[allow(clippy::too_many_arguments)]
fn accept_loop(
    listener: UnixListener,
    policy: McpPolicy,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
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
                if let Some(slot_guard) =
                    try_acquire_slot(&active_clients, MAX_CONCURRENT_CONTROL_CLIENTS)
                {
                    let client_dispatch = Arc::clone(&dispatcher);
                    let client_socket_path = Arc::clone(&socket_path);
                    let client_heartbeat = Arc::clone(&heartbeat);
                    let spawn_result = thread::Builder::new()
                        .name("code-buddy-control-client".into())
                        .spawn(move || {
                            apply_thread_qos(ThreadQosClass::Utility);
                            let _guard = slot_guard;
                            handle_client_stream(
                                stream,
                                policy,
                                client_socket_path,
                                client_heartbeat,
                                client_dispatch,
                            );
                        });
                    if let Err(err) = spawn_result {
                        eprintln!("code-buddy failed to spawn control client thread: {err}");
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
                        .name("code-buddy-health-overflow".into())
                        .spawn(move || {
                            apply_thread_qos(ThreadQosClass::Utility);
                            let _guard = overflow_guard;
                            handle_health_overflow_stream(
                                stream,
                                policy,
                                client_socket_path,
                                client_heartbeat,
                            );
                        });
                    if let Err(err) = spawn_result {
                        eprintln!("code-buddy failed to spawn health overflow thread: {err}");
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
                eprintln!("code-buddy control socket accept error: {err}");
            }
        }
    }
}

/// Serves a single bounded `"health"` or `"ping"` request on the overflow pool while rejecting tool dispatches as busy.
fn handle_health_overflow_stream(
    stream: UnixStream,
    policy: McpPolicy,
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
            let response = handle_control_socket_line_with_health(
                &line,
                policy,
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

/// Serves line-delimited JSON-RPC control and health requests on a general-pool client socket until EOF, error, or I/O timeout.
fn handle_client_stream(
    stream: UnixStream,
    policy: McpPolicy,
    socket_path: Arc<PathBuf>,
    heartbeat: Arc<UiHeartbeat>,
    dispatcher: DispatchFn,
) {
    if let Err(err) = stream.set_read_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
        eprintln!("code-buddy control client set_read_timeout failed: {err}");
        return;
    }
    if let Err(err) = stream.set_write_timeout(Some(CONTROL_SOCKET_IO_TIMEOUT)) {
        eprintln!("code-buddy control client set_write_timeout failed: {err}");
        return;
    }

    let mut writer = match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(err) => {
            eprintln!("code-buddy control client try_clone failed: {err}");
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
                let response = handle_control_socket_line_with_health(
                    &line,
                    policy,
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
}

impl UnixControlClient {
    /// Creates a `UnixControlClient` targeting `socket_path`.
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    /// Executes a validated `ControlCommand` over the native `ctl/call` CLI channel on `control.sock`.
    pub fn execute_ctl(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        self.send_command_with(command, encode_control_ctl_request)
    }

    /// Sends one encoded JSON-RPC 2.0 request over `control.sock` and decodes its typed result (`RULE-027`).
    fn send_command_with(
        &mut self,
        command: ControlCommand,
        encode: fn(i64, &ControlCommand) -> String,
    ) -> Result<JsonValue, ControlError> {
        verify_client_socket_safety(&self.socket_path)?;
        let tool_name = command.tool_name();
        let tier = command.tier();
        let request_line = encode(SOCKET_CLIENT_REQUEST_ID, &command);

        let mut stream = UnixStream::connect(&self.socket_path).map_err(|err| {
            ControlError::ServerUnavailable {
                path: self.socket_path.clone(),
                message: err.to_string(),
            }
        })?;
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
                path: self.socket_path.clone(),
                message: "control socket closed before replying".into(),
            });
        };

        decode_control_socket_response(SOCKET_CLIENT_REQUEST_ID, tool_name, tier, &response_line)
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

/// Probes the Code Buddy desktop app's non-blocking `"health"` endpoint over `socket_path`
/// using the default tight timeout (`HEALTH_PROBE_TIMEOUT`) (`PROG-012`, `PROG-013`).
pub fn probe_control_socket_health(socket_path: &Path) -> HealthReport {
    probe_control_socket_health_with_timeout(socket_path, HEALTH_PROBE_TIMEOUT)
}

/// Probes the Code Buddy desktop app's non-blocking `"health"` endpoint over `socket_path`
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

/// Resolves the target control socket path and runs `code-buddy health`, always returning a
/// structured `HealthReport` suitable for machine-readable JSON output (`PROG-012`, `PROG-013`).
pub fn run_health_cli(socket_path_override: Option<PathBuf>) -> HealthReport {
    let socket_path = match socket_path_override {
        Some(override_path) => match McpConfig::default().resolve_socket_path(Some(&override_path))
        {
            Ok(path) => path,
            Err(err) => {
                return HealthReport::with_detail(
                    HealthStatus::Error,
                    override_path.display().to_string(),
                    err.to_string(),
                );
            }
        },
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
            match config.resolve_socket_path(None) {
                Ok(path) => path,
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

    probe_control_socket_health(&socket_path)
}

impl ControlServer for UnixControlClient {
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        self.send_command_with(command, encode_control_socket_request)
    }
}

/// Resolves the target `control.sock` path and executes a validated `code-buddy ctl` command (`PROG-010`, `PROG-012`).
pub fn run_ctl_cli(
    command: ControlCommand,
    socket_path_override: Option<PathBuf>,
) -> Result<JsonValue, ControlError> {
    let socket_path = match socket_path_override {
        Some(override_path) => McpConfig::default().resolve_socket_path(Some(&override_path))?,
        None => {
            let config = McpConfig::load_default()?;
            config.resolve_socket_path(None)?
        }
    };
    UnixControlClient::new(socket_path).execute_ctl(command)
}

/// Formats a `ControlError` as a typed, machine-readable JSON error object for `code-buddy ctl` stdout (`PROG-012`, `PROG-069`).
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
        | ControlError::Buddy(_) => "execution_failed",
    };
    build_cli_error_json(code, &err.to_string())
}

/// Formats a `CliError` as a typed, machine-readable JSON error object for `code-buddy ctl` stdout (`PROG-012`, `PROG-069`).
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

/// Runs the strictly opt-in `code-buddy mcp` stdio server against `control.sock`.
///
/// Validates configuration before opening any socket (`PROG-075`), keeps `orchestrate` disabled
/// fail-closed unless explicitly opted in via `--allow-orchestrate` or `[mcp] allow_orchestrate = true`,
/// and speaks newline-delimited JSON-RPC 2.0 on stdin/stdout with logs strictly on stderr (`PROG-076`).
pub fn run_mcp_stdio(
    allow_orchestrate_flag: bool,
    socket_path_override: Option<PathBuf>,
    config_path_override: Option<PathBuf>,
) -> Result<(), ControlError> {
    let config = match config_path_override {
        Some(path) => McpConfig::load_required_from_path(&path)?,
        None => McpConfig::load_default()?,
    };
    let policy = McpPolicy::with_orchestrate(allow_orchestrate_flag || config.allow_orchestrate);
    let socket_path = config.resolve_socket_path(socket_path_override.as_deref())?;

    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();

    run_mcp_io(reader, writer, policy, UnixControlClient::new(socket_path))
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
    let mut server = McpServer::new(policy, backend);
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
