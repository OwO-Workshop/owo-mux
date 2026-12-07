//! Fail-closed `~/.config/owo/mcp-policy.toml` loader and Pillar 5 `prompt-user`
//! Micro-Approval Card queue for OwO Mux MCP (`owo_mux_*`).

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::control::{
    CapabilityTier, ControlCommand, ControlError, canonical_mcp_tool_name, current_epoch_ms,
};
#[cfg(unix)]
use crate::host_config::current_euid;
use crate::host_config::default_owo_config_dir;
use crate::json::JsonValue;
use crate::tickets::{parse_toml_string, split_toml_key_value, strip_toml_comment};

/// Canonical filename for the OwO Line unified MCP policy under `~/.config/owo/`.
pub const MCP_POLICY_FILENAME: &str = "mcp-policy.toml";
/// Maximum byte length read from `mcp-policy.toml` (`64 KiB` fail-closed bound).
pub const MAX_MCP_POLICY_BYTES: usize = 64 * 1024;
/// Maximum number of concurrent pending Micro-Approval Cards (anti-DoS bound).
pub const MAX_PENDING_APPROVALS: usize = 64;
/// Default lifetime (10 minutes) for a staged Micro-Approval Card in milliseconds.
pub const APPROVAL_TTL_MS: u64 = 600_000;
/// Maximum number of resolved/expired approval records retained for status polling.
const MAX_RESOLVED_HISTORY: usize = 128;

#[cfg(unix)]
const GROUP_AND_OTHER_BITS: u32 = 0o077;
#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0000_0100;
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0000_0004;

static APPROVAL_NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Fail-closed capability tier from `mcp-policy.schema.json` (`off|read-only|prompt-user|allow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpPolicyTier {
    /// Service is completely disabled; every MCP call fails closed.
    Off,
    /// Only read-only queries execute directly; mutations and orchestration are denied.
    ReadOnly,
    /// Read-only queries execute directly; mutations and orchestration stage a Micro-Approval Card.
    PromptUser,
    /// Everyday read/customize calls execute directly; orchestration requires `allow_orchestrate` or stages a Micro-Approval Card.
    Allow,
}

impl McpPolicyTier {
    /// Canonical lowercase wire string matching `mcp-policy.schema.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::ReadOnly => "read-only",
            Self::PromptUser => "prompt-user",
            Self::Allow => "allow",
        }
    }

    /// Parses a canonical policy tier string (`off`, `read-only`, `prompt-user`, or `allow`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "off" => Some(Self::Off),
            "read-only" => Some(Self::ReadOnly),
            "prompt-user" => Some(Self::PromptUser),
            "allow" => Some(Self::Allow),
            _ => None,
        }
    }
}

/// Effective authorization decision for one MCP tool call under `McpPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpPolicyDecision {
    /// Execute the command directly without human prompting.
    Allow,
    /// Stage a 1-click human Micro-Approval Card (`owo ui approve` / `owo-ui://approve/`).
    PromptUser,
    /// Reject fail-closed with `ControlError::CapabilityDenied`.
    Deny,
}

/// Validated `[services.mux]` slice of `~/.config/owo/mcp-policy.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPolicyFile {
    /// Policy schema version (always `1`).
    pub schema_version: u32,
    /// Top-level fallback tier for services not explicitly configured.
    pub default_action: McpPolicyTier,
    /// Effective tier for `services.mux` (explicit `[services.mux].mode` or `default_action`).
    pub mux_mode: McpPolicyTier,
    /// Fail-closed opt-in for cross-session orchestration tools (`[services.mux].allow_orchestrate`).
    pub allow_orchestrate: bool,
    /// Enforce `LOCAL_PEERPID` PTY-ancestry check blocking agents inside a Mux PTY (`[services.mux].deny_pty_descendants`).
    pub deny_pty_descendants: bool,
    /// Require `getpeereid()` UID match and `LOCAL_PEERTOKEN` verification (`[services.mux].verify_peer_token`).
    pub verify_peer_token: bool,
}

/// Result of reading and validating `~/.config/owo/mcp-policy.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpPolicyLoadOutcome {
    /// Valid `0600` non-symlink `mcp-policy.toml` parsed cleanly.
    Loaded(McpPolicyFile),
    /// Policy file does not exist at the expected path.
    Missing,
    /// Policy file was symlinked, insecurely permissioned, oversized, or malformed; must fail closed to `off`.
    FailedClosed {
        /// Human-readable reason explaining why the policy failed closed.
        reason: String,
    },
}

/// Resolves the canonical `~/.config/owo/mcp-policy.toml` path (honoring `$OWO_CONFIG_DIR` and `$XDG_CONFIG_HOME`).
pub fn default_mcp_policy_path() -> Option<PathBuf> {
    default_owo_config_dir().map(|dir| dir.join(MCP_POLICY_FILENAME))
}

/// Loads `~/.config/owo/mcp-policy.toml` from the default config directory fail-closed.
pub fn load_default_mcp_policy() -> McpPolicyLoadOutcome {
    match default_mcp_policy_path() {
        Some(path) => load_mcp_policy_from_path(&path),
        None => McpPolicyLoadOutcome::Missing,
    }
}

/// Reads and validates `mcp-policy.toml` from `path` strictly fail-closed.
///
/// Rejects symlinks (`O_NOFOLLOW`), non-regular files, group/world-accessible permissions
/// (`mode & 0o077 != 0`), owner UID mismatches, files over `MAX_MCP_POLICY_BYTES`, and any
/// TOML or schema violations, returning `McpPolicyLoadOutcome::FailedClosed`.
pub fn load_mcp_policy_from_path(path: &Path) -> McpPolicyLoadOutcome {
    let link_meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return McpPolicyLoadOutcome::Missing,
        Err(err) => {
            return McpPolicyLoadOutcome::FailedClosed {
                reason: format!("failed to stat {}: {err}", path.display()),
            };
        }
    };
    if link_meta.file_type().is_symlink() {
        return McpPolicyLoadOutcome::FailedClosed {
            reason: format!(
                "{} must not be a symlink (failing closed to off)",
                path.display()
            ),
        };
    }
    if !link_meta.file_type().is_file() {
        return McpPolicyLoadOutcome::FailedClosed {
            reason: format!(
                "{} must be a regular file (failing closed to off)",
                path.display()
            ),
        };
    }
    if let Err(reason) = verify_policy_file_permissions(path, &link_meta) {
        return McpPolicyLoadOutcome::FailedClosed { reason };
    }

    let mut open_options = OpenOptions::new();
    open_options.read(true);
    #[cfg(target_os = "macos")]
    {
        open_options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    }
    let mut file = match open_options.open(path) {
        Ok(file) => file,
        Err(err) => {
            return McpPolicyLoadOutcome::FailedClosed {
                reason: format!("failed to open {} fail-closed: {err}", path.display()),
            };
        }
    };
    let opened_meta = match file.metadata() {
        Ok(meta) => meta,
        Err(err) => {
            return McpPolicyLoadOutcome::FailedClosed {
                reason: format!("failed to inspect opened {}: {err}", path.display()),
            };
        }
    };
    if !opened_meta.file_type().is_file() {
        return McpPolicyLoadOutcome::FailedClosed {
            reason: format!("{} is not a regular file", path.display()),
        };
    }
    #[cfg(unix)]
    if opened_meta.dev() != link_meta.dev() || opened_meta.ino() != link_meta.ino() {
        return McpPolicyLoadOutcome::FailedClosed {
            reason: format!(
                "{} changed concurrently while opening (TOCTOU rejected)",
                path.display()
            ),
        };
    }
    if let Err(reason) = verify_policy_file_permissions(path, &opened_meta) {
        return McpPolicyLoadOutcome::FailedClosed { reason };
    }
    if opened_meta.len() > MAX_MCP_POLICY_BYTES as u64 {
        return McpPolicyLoadOutcome::FailedClosed {
            reason: format!(
                "{} exceeds maximum size of {MAX_MCP_POLICY_BYTES} bytes",
                path.display()
            ),
        };
    }

    let mut raw = Vec::new();
    if let Err(err) = file
        .by_ref()
        .take((MAX_MCP_POLICY_BYTES as u64).saturating_add(1))
        .read_to_end(&mut raw)
    {
        return McpPolicyLoadOutcome::FailedClosed {
            reason: format!("failed to read {}: {err}", path.display()),
        };
    }
    if raw.len() > MAX_MCP_POLICY_BYTES {
        return McpPolicyLoadOutcome::FailedClosed {
            reason: format!(
                "{} exceeds maximum size of {MAX_MCP_POLICY_BYTES} bytes",
                path.display()
            ),
        };
    }
    let content = match String::from_utf8(raw) {
        Ok(text) => text,
        Err(err) => {
            return McpPolicyLoadOutcome::FailedClosed {
                reason: format!("{} is not valid UTF-8: {err}", path.display()),
            };
        }
    };
    match parse_mcp_policy_toml(&content) {
        Ok(policy) => McpPolicyLoadOutcome::Loaded(policy),
        Err(reason) => McpPolicyLoadOutcome::FailedClosed { reason },
    }
}

/// Verifies owner UID and strict `0600` (no group/other access) permissions on Unix.
fn verify_policy_file_permissions(path: &Path, meta: &fs::Metadata) -> Result<(), String> {
    #[cfg(unix)]
    {
        let euid = current_euid();
        if meta.uid() != euid {
            return Err(format!(
                "{} is owned by uid {}, expected current uid {euid}",
                path.display(),
                meta.uid()
            ));
        }
        let mode = meta.permissions().mode() & 0o7777;
        if mode & GROUP_AND_OTHER_BITS != 0 {
            return Err(format!(
                "{} has unsafe mode {:04o}; expected 0600 (no group/other permissions)",
                path.display(),
                mode
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (path, meta);
    Ok(())
}

/// Parses and validates `mcp-policy.toml` content against the Pillar 5 schema fail-closed.
pub fn parse_mcp_policy_toml(content: &str) -> Result<McpPolicyFile, String> {
    let mut section = String::new();
    let mut schema_version: Option<u32> = None;
    let mut default_action: Option<McpPolicyTier> = None;
    let mut seen_fail_closed = false;
    let mut seen_immutable = false;

    let mut seen_mux_section = false;
    let mut mux_mode: Option<McpPolicyTier> = None;
    let mut allow_orchestrate: Option<bool> = None;
    let mut deny_pty_descendants: Option<bool> = None;
    let mut verify_peer_token: Option<bool> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') || line.starts_with("[[") {
                return Err(format!(
                    "mcp-policy.toml line {line_no}: invalid section header `{line}`"
                ));
            }
            let header = line[1..line.len() - 1].trim();
            if header.is_empty() {
                return Err(format!(
                    "mcp-policy.toml line {line_no}: empty section header"
                ));
            }
            if !is_allowed_policy_section(header) {
                return Err(format!(
                    "mcp-policy.toml line {line_no}: unknown section `[{header}]`"
                ));
            }
            section = header.to_string();
            if section == "services.mux" {
                if seen_mux_section {
                    return Err(format!(
                        "mcp-policy.toml line {line_no}: duplicate `[services.mux]` section"
                    ));
                }
                seen_mux_section = true;
            }
            continue;
        }

        let Some((key_raw, val_raw)) = split_toml_key_value(line) else {
            return Err(format!(
                "mcp-policy.toml line {line_no}: expected `key = value`"
            ));
        };
        let key = key_raw.trim();
        let val = val_raw.trim();
        if key.is_empty() || val.is_empty() {
            return Err(format!(
                "mcp-policy.toml line {line_no}: empty key or value"
            ));
        }

        match section.as_str() {
            "" => match key {
                "schema_version" => {
                    if schema_version.is_some() {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `schema_version`"
                        ));
                    }
                    let parsed: u32 = val.parse().map_err(|_| {
                        format!(
                            "mcp-policy.toml line {line_no}: `schema_version` must be integer 1"
                        )
                    })?;
                    if parsed != 1 {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: unsupported `schema_version` {parsed} (expected 1)"
                        ));
                    }
                    schema_version = Some(parsed);
                }
                "default_action" => {
                    if default_action.is_some() {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `default_action`"
                        ));
                    }
                    default_action = Some(parse_policy_tier_value(val, "default_action", line_no)?);
                }
                "fail_closed_on_invalid" => {
                    if seen_fail_closed {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `fail_closed_on_invalid`"
                        ));
                    }
                    seen_fail_closed = true;
                    if !parse_toml_bool(val, "fail_closed_on_invalid", line_no)? {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: `fail_closed_on_invalid` must be true"
                        ));
                    }
                }
                "immutable_via_mcp" => {
                    if seen_immutable {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `immutable_via_mcp`"
                        ));
                    }
                    seen_immutable = true;
                    if !parse_toml_bool(val, "immutable_via_mcp", line_no)? {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: `immutable_via_mcp` must be true"
                        ));
                    }
                }
                other => {
                    return Err(format!(
                        "mcp-policy.toml line {line_no}: unknown top-level key `{other}`"
                    ));
                }
            },
            "services.mux" => match key {
                "mode" => {
                    if mux_mode.is_some() {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `services.mux.mode`"
                        ));
                    }
                    mux_mode = Some(parse_policy_tier_value(val, "services.mux.mode", line_no)?);
                }
                "allow_orchestrate" => {
                    if allow_orchestrate.is_some() {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `services.mux.allow_orchestrate`"
                        ));
                    }
                    allow_orchestrate = Some(parse_toml_bool(
                        val,
                        "services.mux.allow_orchestrate",
                        line_no,
                    )?);
                }
                "deny_pty_descendants" => {
                    if deny_pty_descendants.is_some() {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `services.mux.deny_pty_descendants`"
                        ));
                    }
                    deny_pty_descendants = Some(parse_toml_bool(
                        val,
                        "services.mux.deny_pty_descendants",
                        line_no,
                    )?);
                }
                "verify_peer_token" => {
                    if verify_peer_token.is_some() {
                        return Err(format!(
                            "mcp-policy.toml line {line_no}: duplicate `services.mux.verify_peer_token`"
                        ));
                    }
                    verify_peer_token = Some(parse_toml_bool(
                        val,
                        "services.mux.verify_peer_token",
                        line_no,
                    )?);
                }
                other => {
                    return Err(format!(
                        "mcp-policy.toml line {line_no}: unknown key `{other}` in [services.mux]"
                    ));
                }
            },
            "services" | "profiles" => {
                return Err(format!(
                    "mcp-policy.toml line {line_no}: unexpected key `{key}` directly under `[{section}]` (use subtables)"
                ));
            }
            _ => {
                validate_foreign_policy_entry(key, val, line_no)?;
            }
        }
    }

    let schema_version = schema_version
        .ok_or_else(|| "mcp-policy.toml missing required `schema_version = 1`".to_string())?;
    let default_action = default_action
        .ok_or_else(|| "mcp-policy.toml missing required `default_action`".to_string())?;
    let effective_mux_mode = if seen_mux_section {
        mux_mode
            .ok_or_else(|| "mcp-policy.toml [services.mux] missing required `mode`".to_string())?
    } else {
        default_action
    };

    Ok(McpPolicyFile {
        schema_version,
        default_action,
        mux_mode: effective_mux_mode,
        allow_orchestrate: allow_orchestrate.unwrap_or(false),
        deny_pty_descendants: deny_pty_descendants.unwrap_or(true),
        verify_peer_token: verify_peer_token.unwrap_or(true),
    })
}

/// Returns `true` for schema-valid TOML table headers in `mcp-policy.toml`.
fn is_allowed_policy_section(header: &str) -> bool {
    matches!(
        header,
        "services"
            | "services.control"
            | "services.mux"
            | "services.speak"
            | "services.hardware"
            | "services.macros"
            | "services.print"
            | "services.maker"
            | "services.config"
            | "services.harness"
            | "profiles"
            | "audit"
    ) || header
        .strip_prefix("profiles.")
        .is_some_and(is_valid_profile_section_suffix)
}

/// Validates `[profiles.<name>]` and `[profiles.<name>.services]` section suffixes.
fn is_valid_profile_section_suffix(suffix: &str) -> bool {
    let profile_name = suffix.strip_suffix(".services").unwrap_or(suffix);
    if profile_name.is_empty() || profile_name.len() > 32 {
        return false;
    }
    let mut bytes = profile_name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Parses a quoted `policyTier` TOML string value.
fn parse_policy_tier_value(raw: &str, key: &str, line_no: usize) -> Result<McpPolicyTier, String> {
    let text = parse_toml_string(raw, key, line_no)
        .map_err(|_| format!("mcp-policy.toml line {line_no}: `{key}` must be a quoted string"))?;
    McpPolicyTier::parse(&text).ok_or_else(|| {
        format!(
            "mcp-policy.toml line {line_no}: invalid `{key}` value `{text}` (expected off, read-only, prompt-user, or allow)"
        )
    })
}

/// Validates key and basic TOML value syntax in non-mux sections so malformed TOML fails closed.
fn validate_foreign_policy_entry(key: &str, val: &str, line_no: usize) -> Result<(), String> {
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "mcp-policy.toml line {line_no}: invalid key `{key}`"
        ));
    }
    if val == "true" || val == "false" || val.parse::<i64>().is_ok() {
        return Ok(());
    }
    if val.starts_with('"') {
        parse_toml_string(val, key, line_no).map_err(|_| {
            format!("mcp-policy.toml line {line_no}: malformed string value for `{key}`")
        })?;
        return Ok(());
    }
    if val.starts_with('[') && val.ends_with(']') {
        return Ok(());
    }
    Err(format!(
        "mcp-policy.toml line {line_no}: malformed TOML value `{val}` for `{key}`"
    ))
}

/// Parses a strict TOML boolean literal (`true` or `false`).
fn parse_toml_bool(raw: &str, key: &str, line_no: usize) -> Result<bool, String> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!(
            "mcp-policy.toml line {line_no}: `{key}` must be a boolean (`true` or `false`)"
        )),
    }
}

/// Lifecycle state of a staged Pillar 5 Micro-Approval Card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalStatus {
    /// Waiting for explicit human 1-click approval or cancel/`Escape`.
    Pending,
    /// Approved by the human and dispatched once.
    Approved,
    /// Explicitly denied or cancelled (`Escape`), discarding the staged action.
    Denied,
    /// Exceeded `APPROVAL_TTL_MS` without human approval; failed closed.
    Expired,
}

impl ApprovalStatus {
    /// Lowercase wire name matching `owo-control` and `owo-print` Micro-Approval Cards.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
        }
    }
}

/// Explicit human decision on a staged Micro-Approval Card (never invokable via MCP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalDecision {
    /// Approve and execute the staged action once.
    Approve,
    /// Deny / cancel (`Escape`) and discard the staged action fail-closed.
    Deny,
}

/// Privileged action captured inside a staged Micro-Approval Card.
#[derive(Debug, Clone, PartialEq)]
pub enum StagedApprovalAction {
    /// Execute a validated `ControlCommand` once upon human approval.
    ExecuteCommand(ControlCommand),
    /// Enable runtime `allow_orchestrate` for this OwO Mux session upon human approval.
    EnableOrchestrate {
        /// Optional agent-provided justification shown on the Micro-Approval Card.
        reason: Option<String>,
    },
}

/// Public snapshot of a staged Pillar 5 Micro-Approval Card (`owo ui approve` / `owo-ui://approve/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedApprovalCard {
    /// Unique approval card identifier (`apr_<16 hex>`).
    pub id: String,
    /// Current lifecycle state (`pending`, `approved`, `denied`, or `expired`).
    pub status: ApprovalStatus,
    /// Canonical MCP wire tool name (`owo_mux_<action>`).
    pub tool: String,
    /// Capability tier that triggered `prompt-user` staging.
    pub tier: CapabilityTier,
    /// Short human-readable title shown in the Micro-Approval Card header.
    pub title: String,
    /// Risk badge (`ORCHESTRATE`, `TRUST BOUNDARY`, or `CUSTOMIZE`).
    pub badge: String,
    /// Plain-English summary of what approving this card will do.
    pub summary: String,
    /// Human-inspectable diff/parameter lines rendered in the card body.
    pub diff_lines: Vec<String>,
    /// Marks high-risk/trust-boundary actions (`orchestrate` or `allow_orchestrate`).
    pub danger: bool,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_epoch_ms: u64,
    /// Expiry timestamp in Unix epoch milliseconds.
    pub expires_at_epoch_ms: u64,
    /// Optional resolution outcome note populated once approved, denied, or expired.
    pub result_message: Option<String>,
}

impl StagedApprovalCard {
    /// Serializes the card body itself to JSON.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert(
            "status".into(),
            JsonValue::String(self.status.as_str().into()),
        );
        map.insert("tool".into(), JsonValue::String(self.tool.clone()));
        map.insert("tier".into(), JsonValue::String(self.tier.as_str().into()));
        map.insert("title".into(), JsonValue::String(self.title.clone()));
        map.insert("badge".into(), JsonValue::String(self.badge.clone()));
        map.insert("summary".into(), JsonValue::String(self.summary.clone()));
        map.insert(
            "diff_lines".into(),
            JsonValue::Array(
                self.diff_lines
                    .iter()
                    .map(|line| JsonValue::String(line.clone()))
                    .collect(),
            ),
        );
        map.insert("danger".into(), JsonValue::Bool(self.danger));
        map.insert(
            "created_at_epoch_ms".into(),
            JsonValue::Integer(i64::try_from(self.created_at_epoch_ms).unwrap_or(i64::MAX)),
        );
        map.insert(
            "expires_at_epoch_ms".into(),
            JsonValue::Integer(i64::try_from(self.expires_at_epoch_ms).unwrap_or(i64::MAX)),
        );
        map.insert(
            "result_message".into(),
            match &self.result_message {
                Some(msg) => JsonValue::String(msg.clone()),
                None => JsonValue::Null,
            },
        );
        JsonValue::Object(map)
    }

    /// Serializes the canonical Pillar 5 `prompt_user_required` MCP tool response payload.
    pub fn to_prompt_user_payload(&self) -> JsonValue {
        self.to_envelope_payload("prompt_user_required")
    }

    /// Serializes the read-only status payload returned by `owo_mux_get_approval`.
    pub fn to_status_payload(&self) -> JsonValue {
        self.to_envelope_payload(self.status.as_str())
    }

    fn to_envelope_payload(&self, status: &str) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("approval_id".into(), JsonValue::String(self.id.clone()));
        map.insert("status".into(), JsonValue::String(status.into()));
        map.insert("ui_surface".into(), JsonValue::String("approve".into()));
        map.insert(
            "ui_uri".into(),
            JsonValue::String("owo-ui://approve/".into()),
        );
        map.insert(
            "ui_command".into(),
            JsonValue::String("owo ui approve".into()),
        );
        map.insert("can_agent_self_approve".into(), JsonValue::Bool(false));
        map.insert("card".into(), self.to_json());
        JsonValue::Object(map)
    }
}

/// Internal record pairing a `StagedApprovalCard` with its single-use staged action.
struct StoredApprovalRecord {
    card: StagedApprovalCard,
    action: Option<StagedApprovalAction>,
}

/// Outcome returned to the human UI when resolving a staged Micro-Approval Card.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedApproval {
    /// Updated card snapshot (`Approved` or `Denied`).
    pub card: StagedApprovalCard,
    /// Present only when `decision == ApprovalDecision::Approve`; `None` on `Deny`.
    pub approved_action: Option<StagedApprovalAction>,
}

/// Bounded, fail-closed in-memory queue of staged Pillar 5 Micro-Approval Cards.
///
/// Agents may stage cards via `prompt-user` policy decisions and poll status via
/// `owo_mux_get_approval`, but only the human UI path may call `resolve`.
#[derive(Default)]
pub struct McpApprovalQueue {
    records: BTreeMap<String, StoredApprovalRecord>,
    insertion_order: VecDeque<String>,
}

impl McpApprovalQueue {
    /// Creates an empty `McpApprovalQueue`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stages a `ControlCommand` as a pending Micro-Approval Card at `current_epoch_ms()`.
    pub fn stage_command(
        &mut self,
        command: ControlCommand,
    ) -> Result<StagedApprovalCard, ControlError> {
        self.stage_command_at(command, current_epoch_ms())
    }

    /// Stages a `ControlCommand` as a pending Micro-Approval Card at `now_ms`.
    pub fn stage_command_at(
        &mut self,
        command: ControlCommand,
        now_ms: u64,
    ) -> Result<StagedApprovalCard, ControlError> {
        if let ControlCommand::RequestOrchestrate { reason } = command {
            return self.stage_enable_orchestrate_at(reason, now_ms);
        }
        self.expire_stale(now_ms);
        self.ensure_pending_capacity()?;
        let id = next_approval_id(now_ms);
        let tier = command.tier();
        let tool = canonical_mcp_tool_name(command.tool_name());
        let is_orchestrate = tier == CapabilityTier::Orchestrate;
        let params_preview = truncate_preview(&command.to_wire_params().to_json_string(), 240);
        let card = StagedApprovalCard {
            id: id.clone(),
            status: ApprovalStatus::Pending,
            tool: tool.clone(),
            tier,
            title: format!("Approve {tool}"),
            badge: if is_orchestrate {
                "ORCHESTRATE".into()
            } else {
                "CUSTOMIZE".into()
            },
            summary: format!(
                "Agent requested `{tool}` ({} tier). Approve to run once, or press Escape to cancel.",
                tier.as_str()
            ),
            diff_lines: vec![
                format!("+ tool: {tool}"),
                format!("+ tier: {}", tier.as_str()),
                format!("+ args: {params_preview}"),
            ],
            danger: is_orchestrate,
            created_at_epoch_ms: now_ms,
            expires_at_epoch_ms: now_ms.saturating_add(APPROVAL_TTL_MS),
            result_message: None,
        };
        self.insert_record(id, card.clone(), StagedApprovalAction::ExecuteCommand(command));
        Ok(card)
    }

    /// Stages an explicit `allow_orchestrate` opt-in proposal as a high-risk Micro-Approval Card.
    pub fn stage_enable_orchestrate_at(
        &mut self,
        reason: Option<String>,
        now_ms: u64,
    ) -> Result<StagedApprovalCard, ControlError> {
        self.expire_stale(now_ms);
        self.ensure_pending_capacity()?;
        let id = next_approval_id(now_ms);
        let reason_line = reason
            .as_deref()
            .filter(|r| !r.trim().is_empty())
            .map(|r| format!("+ reason: {}", truncate_preview(r.trim(), 200)))
            .unwrap_or_else(|| "+ reason: (none provided)".into());
        let card = StagedApprovalCard {
            id: id.clone(),
            status: ApprovalStatus::Pending,
            tool: canonical_mcp_tool_name("request_orchestrate"),
            tier: CapabilityTier::Orchestrate,
            title: "Enable OwO Mux Orchestration".into(),
            badge: "TRUST BOUNDARY".into(),
            summary: "Agent requested enabling cross-pane `allow_orchestrate` (`create_session`, `send_keys`, `read_terminal`, `dispatch_ticket`, `quit`). Approve to allow, or press Escape to deny.".into(),
            diff_lines: vec![
                "- [services.mux] allow_orchestrate = false".into(),
                "+ [services.mux] allow_orchestrate = true".into(),
                reason_line,
            ],
            danger: true,
            created_at_epoch_ms: now_ms,
            expires_at_epoch_ms: now_ms.saturating_add(APPROVAL_TTL_MS),
            result_message: None,
        };
        self.insert_record(
            id,
            card.clone(),
            StagedApprovalAction::EnableOrchestrate { reason },
        );
        Ok(card)
    }

    /// Inspects a staged card by ID (read-only; never self-approves).
    pub fn get_at(&mut self, approval_id: &str, now_ms: u64) -> Option<StagedApprovalCard> {
        if !is_valid_approval_id(approval_id) {
            return None;
        }
        self.expire_stale(now_ms);
        self.records.get(approval_id).map(|rec| rec.card.clone())
    }

    /// Returns all currently pending Micro-Approval Cards in oldest-first order.
    pub fn pending_cards_at(&mut self, now_ms: u64) -> Vec<StagedApprovalCard> {
        self.expire_stale(now_ms);
        self.insertion_order
            .iter()
            .filter_map(|id| self.records.get(id))
            .filter(|rec| rec.card.status == ApprovalStatus::Pending)
            .map(|rec| rec.card.clone())
            .collect()
    }

    /// Resolves a pending Micro-Approval Card from the human UI path (single-use, fail-closed).
    pub fn resolve_at(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        now_ms: u64,
    ) -> Result<ResolvedApproval, ControlError> {
        if !is_valid_approval_id(approval_id) {
            return Err(ControlError::InvalidParams {
                tool: "approve".into(),
                message: format!("invalid approval_id `{approval_id}`"),
            });
        }
        self.expire_stale(now_ms);
        let Some(record) = self.records.get_mut(approval_id) else {
            return Err(ControlError::ExecutionFailed(format!(
                "approval card `{approval_id}` not found"
            )));
        };
        if record.card.status != ApprovalStatus::Pending {
            return Err(ControlError::ExecutionFailed(format!(
                "approval card `{approval_id}` is already {}",
                record.card.status.as_str()
            )));
        }
        let action = record.action.take();
        match decision {
            ApprovalDecision::Approve => {
                record.card.status = ApprovalStatus::Approved;
                record.card.result_message = Some("approved by user".into());
                Ok(ResolvedApproval {
                    card: record.card.clone(),
                    approved_action: action,
                })
            }
            ApprovalDecision::Deny => {
                record.card.status = ApprovalStatus::Denied;
                record.card.result_message = Some("cancelled/denied by user".into());
                Ok(ResolvedApproval {
                    card: record.card.clone(),
                    approved_action: None,
                })
            }
        }
    }

    /// Marks any pending card past `expires_at_epoch_ms` as `Expired` and discards its action.
    fn expire_stale(&mut self, now_ms: u64) {
        for record in self.records.values_mut() {
            if record.card.status == ApprovalStatus::Pending
                && now_ms >= record.card.expires_at_epoch_ms
            {
                record.card.status = ApprovalStatus::Expired;
                record.card.result_message = Some("expired without user approval".into());
                record.action = None;
            }
        }
    }

    fn ensure_pending_capacity(&self) -> Result<(), ControlError> {
        let pending_count = self
            .records
            .values()
            .filter(|rec| rec.card.status == ApprovalStatus::Pending)
            .count();
        if pending_count >= MAX_PENDING_APPROVALS {
            return Err(ControlError::ExecutionFailed(format!(
                "too many pending Micro-Approval Cards ({MAX_PENDING_APPROVALS}); resolve or cancel pending cards first"
            )));
        }
        Ok(())
    }

    fn insert_record(
        &mut self,
        id: String,
        card: StagedApprovalCard,
        action: StagedApprovalAction,
    ) {
        self.records.insert(
            id.clone(),
            StoredApprovalRecord {
                card,
                action: Some(action),
            },
        );
        self.insertion_order.push_back(id);
        self.prune_resolved_history();
    }

    fn prune_resolved_history(&mut self) {
        while self.records.len() > MAX_PENDING_APPROVALS + MAX_RESOLVED_HISTORY {
            let Some(oldest_idx) = self.insertion_order.iter().position(|id| {
                self.records
                    .get(id)
                    .is_some_and(|rec| rec.card.status != ApprovalStatus::Pending)
            }) else {
                break;
            };
            if let Some(removed_id) = self.insertion_order.remove(oldest_idx) {
                self.records.remove(&removed_id);
            }
        }
    }
}

/// Validates an approval card identifier (`apr_<16..=32 hex>`).
pub fn is_valid_approval_id(id: &str) -> bool {
    let Some(hex) = id.strip_prefix("apr_") else {
        return false;
    };
    (16..=32).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Generates a unique `apr_<16 lowercase hex>` approval card ID.
fn next_approval_id(now_ms: u64) -> String {
    let seq = APPROVAL_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let mixed = splitmix64(
        now_ms
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(seq.wrapping_mul(0xBF58_476D_1CE4_E5B9))
            ^ pid.rotate_left(17),
    );
    format!("apr_{mixed:016x}")
}

/// Deterministic 64-bit mixer for collision-free approval IDs without extra dependencies.
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Truncates a preview string to at most `max_chars` Unicode scalars.
fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in raw.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}
