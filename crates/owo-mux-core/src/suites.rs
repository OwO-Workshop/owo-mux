use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::domain::SessionId;
use crate::host_config::{
    HostConfigError, MAX_OWO_SHARED_CONFIG_BYTES, MultilineQuote, OWO_SHARED_CONFIG_FILE_NAME,
    advance_multiline_quote_state, parse_key_value, parse_toml_string, parse_toml_string_array,
    read_regular_config_file_bounded, strip_toml_comment, validate_config_path_safety,
};
use crate::owo_ui::{MuxBuiltInSurface, OwOUiSurface};

/// Maximum number of sessions permitted in a single `[suites.<slug>]` definition (`owo.schema.json`).
pub const MAX_SUITE_SESSIONS: usize = 16;

/// Maximum byte length for a suite `label` or `folder_name` (`owo.schema.json`).
pub const MAX_SUITE_LABEL_LEN: usize = 64;

/// Maximum byte length for a suite `workspace` path (`owo.schema.json`).
pub const MAX_SUITE_WORKSPACE_LEN: usize = 256;

/// Canonical metadata for one of the 10 OwO product tools surfaced in `⌘K` `>` and the `+` launcher picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwoQuickOpenTool {
    /// Canonical lowercase product slug (`control`, `speak`, `hardware`, etc.).
    pub slug: &'static str,
    /// Human-readable product name (`"OwO Control"`, `"OwO Pixel"`, etc.).
    pub label: &'static str,
    /// Target `OwOUiSurface` opened inside Center Stage `WKWebView`.
    pub surface: OwOUiSurface,
    /// Space-separated search keywords for `⌘K` fuzzy matching.
    pub keywords: &'static str,
}

/// Ordered list of all 10 canonical OwO products for `> Open OwO <Tool>` Quick-Open and the `+` picker.
pub const OWO_QUICK_OPEN_TOOLS: [OwoQuickOpenTool; 10] = [
    OwoQuickOpenTool {
        slug: "control",
        label: "OwO Control",
        surface: OwOUiSurface::Config,
        keywords: "owo control config theme preferences hub settings ui",
    },
    OwoQuickOpenTool {
        slug: "speak",
        label: "OwO Speak",
        surface: OwOUiSurface::Speak,
        keywords: "owo speak dictation voice transcripts vault audio ui",
    },
    OwoQuickOpenTool {
        slug: "hardware",
        label: "OwO Hardware",
        surface: OwOUiSurface::Hardware,
        keywords: "owo hardware device pad terminal esp32 electronics ui",
    },
    OwoQuickOpenTool {
        slug: "macros",
        label: "OwO Macros",
        surface: OwOUiSurface::Macros,
        keywords: "owo macros workflow hotkey automation triggers ui",
    },
    OwoQuickOpenTool {
        slug: "maker",
        label: "OwO Maker",
        surface: OwOUiSurface::Maker,
        keywords: "owo maker cad ecad blender dfm fabrication build123d ui",
    },
    OwoQuickOpenTool {
        slug: "print",
        label: "OwO Print",
        surface: OwOUiSurface::Print,
        keywords: "owo print 3d printer slicer queue bambu stl ui",
    },
    OwoQuickOpenTool {
        slug: "engine",
        label: "OwO Engine",
        surface: OwOUiSurface::Engine,
        keywords: "owo engine game studio scene entity shader playtest ui",
    },
    OwoQuickOpenTool {
        slug: "pixel",
        label: "OwO Pixel",
        surface: OwOUiSurface::Pixel,
        keywords: "owo pixel sprite canvas art editor palette layers ui",
    },
    OwoQuickOpenTool {
        slug: "room",
        label: "OwO Room",
        surface: OwOUiSurface::Room,
        keywords: "owo room collaborative multiplayer share presence ui",
    },
    OwoQuickOpenTool {
        slug: "harness",
        label: "OwO Harness",
        surface: OwOUiSurface::Harness,
        keywords: "owo harness agents audit tickets runbook orchestration ui",
    },
];

/// Canonical session slug permitted inside `[suites.<slug>].sessions` (`owo.schema.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuiteSessionSlug {
    /// Local Driver Terminal PTY bound to the suite workspace.
    Terminal,
    /// OwO Mux settings surface (`owo-ui://mux/`).
    Mux,
    /// OwO Control hub surface (`owo-ui://config/`).
    Control,
    /// OwO Speak surface (`owo-ui://speak/`).
    Speak,
    /// OwO Hardware surface (`owo-ui://hardware/`).
    Hardware,
    /// OwO Macros surface (`owo-ui://macros/`).
    Macros,
    /// OwO Maker surface (`owo-ui://maker/`).
    Maker,
    /// OwO Print surface (`owo-ui://print/`).
    Print,
    /// OwO Engine surface (`owo-ui://engine/`).
    Engine,
    /// OwO Pixel surface (`owo-ui://pixel/`).
    Pixel,
    /// OwO Room surface (`owo-ui://room/`).
    Room,
    /// OwO Harness surface (`owo-ui://harness/`).
    Harness,
    /// Built-in OwO Mux System Monitor surface (`owo-mux://system-monitor`).
    Monitor,
}

impl SuiteSessionSlug {
    /// Parses a canonical suite session slug from `owo.toml` or RPC input.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "terminal" => Some(Self::Terminal),
            "mux" => Some(Self::Mux),
            "control" | "config" => Some(Self::Control),
            "speak" => Some(Self::Speak),
            "hardware" => Some(Self::Hardware),
            "macros" => Some(Self::Macros),
            "maker" => Some(Self::Maker),
            "print" => Some(Self::Print),
            "engine" => Some(Self::Engine),
            "pixel" => Some(Self::Pixel),
            "room" => Some(Self::Room),
            "harness" => Some(Self::Harness),
            "monitor" => Some(Self::Monitor),
            _ => None,
        }
    }

    /// Lowercase wire slug matching `owo.schema.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Mux => "mux",
            Self::Control => "control",
            Self::Speak => "speak",
            Self::Hardware => "hardware",
            Self::Macros => "macros",
            Self::Maker => "maker",
            Self::Print => "print",
            Self::Engine => "engine",
            Self::Pixel => "pixel",
            Self::Room => "room",
            Self::Harness => "harness",
            Self::Monitor => "monitor",
        }
    }

    /// Concise display label for suite summaries and session titles.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal (Driver)",
            Self::Mux => "Settings",
            Self::Control => "OwO Control",
            Self::Speak => "OwO Speak",
            Self::Hardware => "OwO Hardware",
            Self::Macros => "OwO Macros",
            Self::Maker => "OwO Maker",
            Self::Print => "OwO Print",
            Self::Engine => "OwO Engine",
            Self::Pixel => "OwO Pixel",
            Self::Room => "OwO Room",
            Self::Harness => "OwO Harness",
            Self::Monitor => "System Monitor",
        }
    }

    /// Maps this slug to its target `OwOUiSurface`, when it opens an `owo-ui://` product WebView.
    pub const fn to_owo_ui_surface(self) -> Option<OwOUiSurface> {
        match self {
            Self::Mux => Some(OwOUiSurface::Mux),
            Self::Control => Some(OwOUiSurface::Config),
            Self::Speak => Some(OwOUiSurface::Speak),
            Self::Hardware => Some(OwOUiSurface::Hardware),
            Self::Macros => Some(OwOUiSurface::Macros),
            Self::Maker => Some(OwOUiSurface::Maker),
            Self::Print => Some(OwOUiSurface::Print),
            Self::Engine => Some(OwOUiSurface::Engine),
            Self::Pixel => Some(OwOUiSurface::Pixel),
            Self::Room => Some(OwOUiSurface::Room),
            Self::Harness => Some(OwOUiSurface::Harness),
            Self::Terminal | Self::Monitor => None,
        }
    }

    /// Maps this slug to its built-in `MuxBuiltInSurface`, when applicable.
    pub const fn to_built_in_surface(self) -> Option<MuxBuiltInSurface> {
        match self {
            Self::Monitor => Some(MuxBuiltInSurface::SystemMonitor),
            _ => None,
        }
    }
}

/// Outcome of launching or focusing a multi-tool workspace suite inside a named sidebar folder (`#698`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSuiteOutcome {
    /// Canonical suite slug (`game`, `hardware`, `print`, or user-defined key).
    pub suite: String,
    /// Stable sidebar folder identifier grouping the suite's sessions.
    pub folder_id: String,
    /// Human-readable sidebar folder name (for example `"Game Studio"`).
    pub folder_name: String,
    /// Resolved workspace path bound to the suite's Driver Terminal and Browser sessions, if any.
    pub workspace: Option<String>,
    /// Live Driver Terminal session inside the suite folder, when the suite includes `"terminal"`.
    pub driver_session_id: Option<SessionId>,
    /// Ordered session IDs belonging to this suite in definition order.
    pub session_ids: Vec<SessionId>,
    /// Session IDs newly created by this invocation (empty when focused idempotently).
    pub created_session_ids: Vec<SessionId>,
    /// Primary session focused after opening the suite.
    pub focused_session_id: Option<SessionId>,
}

/// Multi-tool workspace suite definition spawning grouped sessions in one sidebar folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuiteDefinition {
    /// Canonical lowercase suite slug (`game`, `hardware`, `print`, or user-defined key).
    pub slug: String,
    /// Human-readable display name shown in `⌘K` and the `+` launcher picker.
    pub label: String,
    /// Ordered list of session slugs to open inside the suite's sidebar folder.
    pub sessions: Vec<SuiteSessionSlug>,
    /// Sidebar folder name grouping the suite's sessions.
    pub folder_name: String,
    /// Optional workspace path bound to the suite's Terminal PTY and coupled drivers.
    pub workspace: Option<String>,
    /// `true` for the canonical built-in suites (`game`, `hardware`, `print`).
    pub is_builtin: bool,
}

impl SuiteDefinition {
    /// Returns a concise comma-separated summary of the suite's member sessions.
    pub fn sessions_summary(&self) -> String {
        self.sessions
            .iter()
            .map(|slug| slug.label())
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

/// Returns the 3 canonical built-in OwO workspace suites (`game`, `hardware`, `print`).
pub fn builtin_suites() -> Vec<SuiteDefinition> {
    vec![
        SuiteDefinition {
            slug: "game".to_string(),
            label: "Game Studio".to_string(),
            sessions: vec![
                SuiteSessionSlug::Terminal,
                SuiteSessionSlug::Pixel,
                SuiteSessionSlug::Engine,
            ],
            folder_name: "Game Studio".to_string(),
            workspace: None,
            is_builtin: true,
        },
        SuiteDefinition {
            slug: "hardware".to_string(),
            label: "Hardware Lab".to_string(),
            sessions: vec![
                SuiteSessionSlug::Terminal,
                SuiteSessionSlug::Hardware,
                SuiteSessionSlug::Maker,
                SuiteSessionSlug::Print,
            ],
            folder_name: "Hardware Lab".to_string(),
            workspace: None,
            is_builtin: true,
        },
        SuiteDefinition {
            slug: "print".to_string(),
            label: "Print Station".to_string(),
            sessions: vec![SuiteSessionSlug::Terminal, SuiteSessionSlug::Print],
            folder_name: "Print Station".to_string(),
            workspace: None,
            is_builtin: true,
        },
    ]
}

/// Merged collection of built-in and user-defined `[suites.<slug>]` definitions from `owo.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwoSuitesConfig {
    /// Ordered suites: built-in defaults (with user overrides applied) followed by user suites.
    pub suites: Vec<SuiteDefinition>,
}

impl Default for OwoSuitesConfig {
    fn default() -> Self {
        Self {
            suites: builtin_suites(),
        }
    }
}

impl OwoSuitesConfig {
    /// Resolves a suite by canonical slug (case-insensitive) or exact display label.
    pub fn resolve(&self, slug_or_label: &str) -> Option<&SuiteDefinition> {
        let trimmed = slug_or_label.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        self.suites
            .iter()
            .find(|suite| suite.slug == lower)
            .or_else(|| {
                self.suites
                    .iter()
                    .find(|suite| suite.label.eq_ignore_ascii_case(trimmed))
            })
    }
}

/// Validates a suite slug against `^[a-z0-9][a-z0-9_-]{0,31}$` (`owo.schema.json`).
pub fn is_valid_suite_slug(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.iter().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_'
    })
}

/// Validates a suite `workspace` path against length, control characters, and `..` traversal.
pub fn validate_suite_workspace(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SUITE_WORKSPACE_LEN {
        return Err(format!(
            "workspace must be 1..={MAX_SUITE_WORKSPACE_LEN} characters"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("workspace must not contain control characters".to_string());
    }
    if trimmed.split(['/', '\\']).any(|segment| segment == "..") {
        return Err("workspace must not contain `..` path traversal segments".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validates a suite `label` or `folder_name` against length and control characters.
pub fn validate_suite_name(raw: &str, field: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SUITE_LABEL_LEN {
        return Err(format!(
            "{field} must be 1..={MAX_SUITE_LABEL_LEN} characters"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters"));
    }
    Ok(trimmed.to_string())
}

#[derive(Default)]
struct RawSuiteBuilder {
    label: Option<String>,
    sessions: Option<Vec<SuiteSessionSlug>>,
    folder_name: Option<String>,
    workspace: Option<String>,
}

/// Parses `[suites.<slug>]` definitions from `owo.toml` and merges them with built-in suites.
pub fn parse_suites_config_toml(source: &str) -> Result<OwoSuitesConfig, HostConfigError> {
    #[derive(Clone, PartialEq, Eq)]
    enum Section {
        Root,
        Suite(String),
        Other,
    }

    let mut section = Section::Root;
    let mut multiline = MultilineQuote::None;
    let mut builders: BTreeMap<String, RawSuiteBuilder> = BTreeMap::new();

    for (index, raw_line) in source.lines().enumerate() {
        let line_num = index + 1;
        if multiline != MultilineQuote::None {
            multiline = advance_multiline_quote_state(raw_line, multiline);
            continue;
        }
        let next_multiline = advance_multiline_quote_state(raw_line, MultilineQuote::None);
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() {
            multiline = next_multiline;
            continue;
        }
        if stripped.starts_with("[[") && stripped.ends_with("]]") {
            section = Section::Other;
            multiline = next_multiline;
            continue;
        }
        if let Some(inner) = stripped
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            let parts: Vec<&str> = inner
                .split('.')
                .map(|part| part.trim().trim_matches('"').trim_matches('\''))
                .collect();
            section = match parts.as_slice() {
                ["suites", slug] => {
                    if !is_valid_suite_slug(slug) {
                        return Err(HostConfigError::InvalidField {
                            host_id: format!("suites.{slug}"),
                            field: "slug",
                            reason: format!(
                                "suite slug `{slug}` must match ^[a-z0-9][a-z0-9_-]{{0,31}}$"
                            ),
                        });
                    }
                    builders.entry((*slug).to_string()).or_default();
                    Section::Suite((*slug).to_string())
                }
                _ => Section::Other,
            };
            multiline = next_multiline;
            continue;
        }

        if section != Section::Other
            && let Ok((key, value)) = parse_key_value(stripped, line_num)
        {
            let parts: Vec<&str> = key
                .split('.')
                .map(|part| part.trim().trim_matches('"').trim_matches('\''))
                .collect();
            let target: Option<(String, &str)> = match (&section, parts.as_slice()) {
                (Section::Suite(slug), [field]) => Some((slug.clone(), *field)),
                (Section::Root, ["suites", slug, field]) => {
                    if !is_valid_suite_slug(slug) {
                        return Err(HostConfigError::InvalidField {
                            host_id: format!("suites.{slug}"),
                            field: "slug",
                            reason: format!(
                                "suite slug `{slug}` must match ^[a-z0-9][a-z0-9_-]{{0,31}}$"
                            ),
                        });
                    }
                    Some(((*slug).to_string(), *field))
                }
                _ => None,
            };
            if let Some((slug, field)) = target {
                let entry = builders.entry(slug.clone()).or_default();
                let host_id = format!("suites.{slug}");
                match field {
                    "label" => {
                        let parsed = parse_toml_string(value, line_num)?;
                        let validated = validate_suite_name(&parsed, "label").map_err(|reason| {
                            HostConfigError::InvalidField {
                                host_id,
                                field: "label",
                                reason,
                            }
                        })?;
                        entry.label = Some(validated);
                    }
                    "folder_name" => {
                        let parsed = parse_toml_string(value, line_num)?;
                        let validated =
                            validate_suite_name(&parsed, "folder_name").map_err(|reason| {
                                HostConfigError::InvalidField {
                                    host_id,
                                    field: "folder_name",
                                    reason,
                                }
                            })?;
                        entry.folder_name = Some(validated);
                    }
                    "workspace" => {
                        let parsed = parse_toml_string(value, line_num)?;
                        let validated = validate_suite_workspace(&parsed).map_err(|reason| {
                            HostConfigError::InvalidField {
                                host_id,
                                field: "workspace",
                                reason,
                            }
                        })?;
                        entry.workspace = Some(validated);
                    }
                    "sessions" => {
                        let raw_sessions = parse_toml_string_array(value, line_num)?;
                        if raw_sessions.is_empty() || raw_sessions.len() > MAX_SUITE_SESSIONS {
                            return Err(HostConfigError::InvalidField {
                                host_id,
                                field: "sessions",
                                reason: format!(
                                    "sessions must contain 1..={MAX_SUITE_SESSIONS} entries"
                                ),
                            });
                        }
                        let mut parsed_sessions = Vec::with_capacity(raw_sessions.len());
                        for raw_slug in raw_sessions {
                            let Some(parsed_slug) = SuiteSessionSlug::parse(&raw_slug) else {
                                return Err(HostConfigError::InvalidField {
                                    host_id,
                                    field: "sessions",
                                    reason: format!("unknown suite session slug `{raw_slug}`"),
                                });
                            };
                            parsed_sessions.push(parsed_slug);
                        }
                        entry.sessions = Some(parsed_sessions);
                    }
                    _ => {}
                }
            }
        }
        multiline = next_multiline;
    }

    let mut merged = builtin_suites();
    for (slug, builder) in builders {
        let Some(sessions) = builder.sessions else {
            return Err(HostConfigError::InvalidField {
                host_id: format!("suites.{slug}"),
                field: "sessions",
                reason: "suite definition requires a non-empty `sessions` array".to_string(),
            });
        };
        if let Some(existing) = merged.iter_mut().find(|suite| suite.slug == slug) {
            let label = builder.label.unwrap_or_else(|| existing.label.clone());
            let folder_name = builder.folder_name.unwrap_or_else(|| label.clone());
            existing.label = label;
            existing.folder_name = folder_name;
            existing.sessions = sessions;
            existing.workspace = builder.workspace;
        } else {
            let label = builder.label.unwrap_or_else(|| slug.clone());
            let folder_name = builder.folder_name.unwrap_or_else(|| label.clone());
            merged.push(SuiteDefinition {
                slug,
                label,
                sessions,
                folder_name,
                workspace: builder.workspace,
                is_builtin: false,
            });
        }
    }

    Ok(OwoSuitesConfig { suites: merged })
}

/// Reads and parses `[suites.*]` from `path` with non-symlink `O_NOFOLLOW` and size bounds.
pub fn load_suites_config_from_path(path: &Path) -> Result<OwoSuitesConfig, HostConfigError> {
    let Some(content) = read_regular_config_file_bounded(path, MAX_OWO_SHARED_CONFIG_BYTES)? else {
        return Ok(OwoSuitesConfig::default());
    };
    parse_suites_config_toml(&content)
}

/// Loads `[suites.*]` from `config_dir/owo.toml`, falling back cleanly to built-in suites on error.
#[must_use]
pub fn load_suites_config_from_config_dir(
    config_dir: &Path,
) -> (OwoSuitesConfig, Option<HostConfigError>) {
    if !config_dir.is_absolute() {
        return (
            OwoSuitesConfig::default(),
            Some(HostConfigError::Io {
                path: config_dir.display().to_string(),
                message: "config directory must be an absolute path".into(),
            }),
        );
    }
    if let Err(err) = validate_config_path_safety(config_dir) {
        return (OwoSuitesConfig::default(), Some(err));
    }
    match fs::symlink_metadata(config_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return (
                OwoSuitesConfig::default(),
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: "config directory must be a real directory, not a symlink".into(),
                }),
            );
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return (OwoSuitesConfig::default(), None);
        }
        Err(err) => {
            return (
                OwoSuitesConfig::default(),
                Some(HostConfigError::Io {
                    path: config_dir.display().to_string(),
                    message: format!("stat config directory failed: {err}"),
                }),
            );
        }
    }

    let owo_path = config_dir.join(OWO_SHARED_CONFIG_FILE_NAME);
    match load_suites_config_from_path(&owo_path) {
        Ok(cfg) => (cfg, None),
        Err(err) => (OwoSuitesConfig::default(), Some(err)),
    }
}
