use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;

use crate::artifacts::{
    RenderableFileCategory, classify_renderable_extension, expand_tilde_path,
    is_renderable_artifact_file, percent_decode_path,
};
use crate::domain::{HostId, SessionId};
use crate::selection::{
    find_next_url_scheme, is_likely_file_path, scan_url_end, split_path_line_col_suffix,
    strip_ascii_prefix_ignore_case, strip_http_scheme_prefix, trim_path_wrappers,
    trim_trailing_url_punctuation,
};
use crate::simd;
use crate::terminal::TerminalSnapshot;

/// Maximum number of deduplicated discovered artifacts retained per Session (64 covers long agent threads while bounding memory and UI list size).
pub const MAX_ARTIFACTS_PER_SESSION: usize = 64;
/// Maximum byte length buffered per line by `ArtifactStreamScanner` before truncating until newline (2 KiB covers long URLs while bounding per-Session memory).
pub(crate) const MAX_STREAM_LINE_BYTES: usize = 2_048;
/// Maximum subsequent non-empty lines checked for a target paired with a `📄 Artifact - <title>` header (2 handles immediate and blank-line-separated blocks).
const PENDING_ARTIFACT_HEADER_MAX_LINES: u8 = 2;
/// URL prefix of claude.ai artifacts published by the `claude-artifacts` MCP and echoed by `artifact.sh`, the only `http(s)` target discovery keeps (`#372`).
const CLAUDE_ARTIFACT_URL_PREFIX: &str = "https://claude.ai/artifact/";
/// Byte length of a claude.ai artifact id, 22 matches every observed publish result.
const CLAUDE_ARTIFACT_ID_LEN: usize = 22;
/// Maximum Unicode scalar count preserved for a discovered artifact's display title (120 keeps single-line UI rows readable and bounded).
const MAX_ARTIFACT_TITLE_CHARS: usize = 120;
/// Maximum byte length accepted for a discovered URL or file path target (4 KiB matches `MAX_OSC8_HYPERLINK_BYTES` for long signed URLs).
const MAX_ARTIFACT_TARGET_BYTES: usize = 4_096;
/// Maximum byte length accepted for an SSH Host alias in `artifact pull <host>` (128 exceeds realistic DNS/SSH host aliases while rejecting garbage).
const MAX_PULL_HOST_BYTES: usize = 128;
/// Maximum character length preserved by `safe_artifact_filename` before trimming dashes (40 matches `cut -c1-40` in `artifact.sh`).
pub const MAX_SAFE_ARTIFACT_FILENAME_CHARS: usize = 40;
/// Fallback stem returned by `safe_artifact_filename` when a title contains no ASCII alphanumeric characters (matches `artifact.sh`).
const FALLBACK_SAFE_ARTIFACT_FILENAME: &str = "artifact";
/// Reserved raw filename stem used by `artifact.sh`'s `latest.html` pointer (`PROG-051`).
const RESERVED_LATEST_RAW_STEM: &str = "latest";
/// Replacement stem returned by `safe_artifact_filename` when a title sanitizes to the reserved `latest` pointer name (matches `artifact.sh`).
const RESERVED_LATEST_ARTIFACT_FILENAME: &str = "latest-artifact";
/// ASCII Escape byte (`ESC`).
const ASCII_ESC: u8 = 0x1B;
/// ASCII Bell byte (`BEL`), terminating OSC sequences.
const ASCII_BEL: u8 = 0x07;
/// ASCII Cancel byte (`CAN`), aborting control sequences per ECMA-48.
const ASCII_CAN: u8 = 0x18;
/// ASCII Substitute byte (`SUB`), aborting control sequences per ECMA-48.
const ASCII_SUB: u8 = 0x1A;
/// Exclusive upper bound of ASCII C0 control characters (`0x00..0x20`).
const ASCII_CONTROL_LIMIT: u8 = 0x20;
/// Lower bound of CSI final bytes (`0x40..=0x7E`).
const CSI_FINAL_MIN: u8 = 0x40;
/// Upper bound of CSI final bytes (`0x40..=0x7E`).
const CSI_FINAL_MAX: u8 = 0x7E;

/// Visual and wire classification of a chat-discovered Artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscoveredArtifactKind {
    /// Live `http://` or `https://` URL (including `localhost:<port>` / `127.0.0.1:<port>`).
    Url,
    /// Renderable `.html` or `.htm` file path.
    Html,
    /// Renderable `.svg` vector image file path.
    Svg,
    /// Renderable raster image file path (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`).
    Image,
    /// Renderable `.pdf` document file path.
    Pdf,
    /// Native Antigravity brain `.md` document file path.
    Markdown,
    /// Remote-Host `artifact pull <host>` target emitted by `artifact.sh`.
    RemotePull,
}

impl DiscoveredArtifactKind {
    /// Short uppercase badge text displayed in the Artifacts list UI.
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Url => "URL",
            Self::Html => RenderableFileCategory::Html.badge_label(),
            Self::Svg => RenderableFileCategory::Svg.badge_label(),
            Self::Image => RenderableFileCategory::Image.badge_label(),
            Self::Pdf => RenderableFileCategory::Pdf.badge_label(),
            Self::Markdown => RenderableFileCategory::Markdown.badge_label(),
            Self::RemotePull => "PULL",
        }
    }

    /// Lowercase wire name serialized in `control.rs` `get_state` JSON payloads.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Url => "url",
            Self::Html => "html",
            Self::Svg => "svg",
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Markdown => "markdown",
            Self::RemotePull => "remote_pull",
        }
    }
}

/// Discovery provenance priority used when upgrading titles on deduplicated re-sightings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiscoveredArtifactSource {
    /// Extracted from terminal text lines or soft-wrapped viewport rows.
    Text = 0,
    /// Emitted natively via an OSC 8 terminal hyperlink escape sequence.
    Osc8 = 1,
    /// Emitted via an explicit `📄 Artifact - <title>` block (highest priority).
    ArtifactBlock = 2,
}

impl DiscoveredArtifactSource {
    /// Lowercase wire name serialized in `control.rs` `get_state` JSON payloads.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Osc8 => "osc8",
            Self::ArtifactBlock => "artifact_block",
        }
    }
}

/// Concrete openable target of a chat-discovered Artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveredArtifactTarget {
    /// Live `http://` or `https://` URL openable directly in `WKWebView` or external browser.
    Url(String),
    /// Local or remote-Host filesystem path to a renderable artifact file.
    FilePath(String),
    /// Remote-Host `artifact pull <host>` reference emitted by `artifact.sh`.
    RemotePull { host: String },
}

impl DiscoveredArtifactTarget {
    /// Returns a human-readable muted subtitle string for the Artifacts list row.
    pub fn display_target(&self) -> String {
        match self {
            Self::Url(url) => url.clone(),
            Self::FilePath(path) => path.clone(),
            Self::RemotePull { host } => format!("artifact pull {host}"),
        }
    }
}

/// Deduplicated chat Artifact tracked for a Session and surfaced in the Artifacts tab and `get_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredArtifact {
    /// Normalized deduplication key unique within a Session's ring buffer.
    pub dedup_key: String,
    /// Session that emitted this Artifact.
    pub session_id: SessionId,
    /// Host associated with this Artifact (the Session's Host, or target host for local-Session `RemotePull`).
    pub host_id: HostId,
    /// `true` when opening requires remote SSH pull (`#104`) instead of direct local loopback serving.
    pub is_remote_file: bool,
    /// Format classification driving the row badge.
    pub kind: DiscoveredArtifactKind,
    /// Highest-priority provenance observed for this Artifact.
    pub source: DiscoveredArtifactSource,
    /// Human-readable title (`📄 Artifact - <title>`, filename, or concise host/path).
    pub title: String,
    /// Openable target payload.
    pub target: DiscoveredArtifactTarget,
    /// Monotonic discovery/promotion sequence number for newest-first ordering across Sessions.
    pub last_seen_seq: u64,
}

impl DiscoveredArtifact {
    /// Returns `true` when this artifact originated from an explicit `📄 Artifact - <title>` block (`#104`).
    pub const fn is_explicit_artifact_block(&self) -> bool {
        matches!(self.source, DiscoveredArtifactSource::ArtifactBlock)
    }
}

/// Intermediate parser output emitted by Layer 1 streaming, OSC 8, or Layer 2 viewport scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawArtifactCandidate {
    /// Classification of the extracted target.
    pub kind: DiscoveredArtifactKind,
    /// Provenance priority of this sighting.
    pub source: DiscoveredArtifactSource,
    /// Explicit human title when paired with a `📄 Artifact - <title>` block, or `None` to derive one.
    pub title: Option<String>,
    /// Extracted target value.
    pub target: DiscoveredArtifactTarget,
}

/// Session metadata needed to contextualize a `RawArtifactCandidate` into a `DiscoveredArtifact`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DiscoveryContext<'a> {
    /// Owning Session identifier.
    pub(crate) session_id: SessionId,
    /// Host executing `session_id`.
    pub(crate) session_host_id: &'a HostId,
    /// Identifier of the local Host running OwO Mux.
    pub(crate) local_host_id: &'a HostId,
    /// Session's latest known working directory for resolving relative paths, if available.
    pub(crate) working_directory: Option<&'a str>,
}

/// Per-Session deduplicated bounded ring buffer storing up to `MAX_ARTIFACTS_PER_SESSION` items newest-first.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionArtifacts {
    /// Deduplicated artifacts stored newest-first up to `MAX_ARTIFACTS_PER_SESSION`.
    items: Vec<DiscoveredArtifact>,
    /// Original pre-CWD-resolution paths for Layer-1 `Text` `FilePath` entries so Layer 2 can evict broken wrapped tails.
    raw_layer1_paths: HashMap<String, String>,
    /// Bounded newest-first archive of artifacts removed specifically because they were not found, enabling automatic restore if found again.
    missing_archive: Vec<DiscoveredArtifact>,
}

impl SessionArtifacts {
    /// Returns discovered artifacts for this Session ordered newest-first.
    pub(crate) fn items(&self) -> &[DiscoveredArtifact] {
        &self.items
    }

    /// Returns archived missing artifacts for this Session ordered newest-first.
    pub(crate) fn missing_items(&self) -> &[DiscoveredArtifact] {
        &self.missing_archive
    }

    /// Returns the number of discovered artifacts currently stored for this Session.
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// Clears all discovered and archived missing artifacts for this Session, returning `true` when any visible item was removed.
    pub(crate) fn clear(&mut self) -> bool {
        let had_visible = !self.items.is_empty();
        self.items.clear();
        self.raw_layer1_paths.clear();
        self.missing_archive.clear();
        had_visible
    }

    /// Removes the visible artifact matching `dedup_key` along with any Layer-1 raw path entry, returning the removed item if present.
    pub(crate) fn remove_by_dedup_key(&mut self, dedup_key: &str) -> Option<DiscoveredArtifact> {
        let index = self
            .items
            .iter()
            .position(|entry| entry.dedup_key == dedup_key)?;
        let removed = self.items.remove(index);
        self.raw_layer1_paths.remove(&removed.dedup_key);
        Some(removed)
    }

    /// Archives `artifact` in the bounded per-Session missing set ordered newest-first by `last_seen_seq`.
    pub(crate) fn archive_missing(&mut self, artifact: DiscoveredArtifact) {
        self.missing_archive
            .retain(|entry| entry.dedup_key != artifact.dedup_key);
        let insert_idx = self
            .missing_archive
            .iter()
            .position(|entry| entry.last_seen_seq < artifact.last_seen_seq)
            .unwrap_or(self.missing_archive.len());
        if insert_idx >= MAX_ARTIFACTS_PER_SESSION {
            return;
        }
        self.missing_archive.insert(insert_idx, artifact);
        if self.missing_archive.len() > MAX_ARTIFACTS_PER_SESSION {
            self.missing_archive.drain(MAX_ARTIFACTS_PER_SESSION..);
        }
    }

    /// Restores `artifact` in `last_seen_seq` newest-first order while removing it from `missing_archive`, respecting `MAX_ARTIFACTS_PER_SESSION` and skipping duplicates.
    pub(crate) fn restore_artifact(&mut self, artifact: DiscoveredArtifact) -> bool {
        self.missing_archive
            .retain(|entry| entry.dedup_key != artifact.dedup_key);
        if self
            .items
            .iter()
            .any(|entry| entry.dedup_key == artifact.dedup_key)
        {
            return false;
        }
        let insert_idx = self
            .items
            .iter()
            .position(|entry| entry.last_seen_seq < artifact.last_seen_seq)
            .unwrap_or(self.items.len());
        if insert_idx >= MAX_ARTIFACTS_PER_SESSION {
            return false;
        }
        self.items.insert(insert_idx, artifact);
        if self.items.len() > MAX_ARTIFACTS_PER_SESSION {
            for evicted in self.items.drain(MAX_ARTIFACTS_PER_SESSION..) {
                self.raw_layer1_paths.remove(&evicted.dedup_key);
            }
        }
        true
    }

    /// Inserts or updates a candidate in the bounded ring buffer, returning `true` if visible state changed.
    ///
    /// Layer 1 streaming and OSC 8 pass `promote_existing = true` so re-sightings move to the top;
    /// Layer 2 viewport scans pass `promote_existing = false` so static on-screen artifacts never churn order,
    /// and evict earlier Layer-1 broken wrapped tail entries whose suffix matches the reconstructed full path.
    /// Monotonic sequence numbers saturate at `u64::MAX` on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub(crate) fn record(
        &mut self,
        candidate: RawArtifactCandidate,
        context: DiscoveryContext<'_>,
        next_seq: &mut u64,
        promote_existing: bool,
        reconstructed_wrapped_line: bool,
    ) -> bool {
        let session_is_remote = context.session_host_id != context.local_host_id;
        let raw_file_path = match &candidate.target {
            DiscoveredArtifactTarget::FilePath(raw) => Some(raw.clone()),
            _ => None,
        };
        let (target, host_id, is_remote_file) = match candidate.target {
            DiscoveredArtifactTarget::Url(url) => (
                DiscoveredArtifactTarget::Url(url),
                context.session_host_id.clone(),
                false,
            ),
            DiscoveredArtifactTarget::FilePath(path) => {
                let resolved = resolve_relative_artifact_path(&path, context.working_directory);
                (
                    DiscoveredArtifactTarget::FilePath(resolved),
                    context.session_host_id.clone(),
                    session_is_remote,
                )
            }
            DiscoveredArtifactTarget::RemotePull { host } => {
                let target_host_id = if session_is_remote {
                    context.session_host_id.clone()
                } else {
                    HostId::new(host.clone())
                };
                (
                    DiscoveredArtifactTarget::RemotePull { host },
                    target_host_id,
                    true,
                )
            }
        };

        let explicit_title = candidate.title.as_deref().and_then(sanitize_title);
        let dedup_key = compute_dedup_key(&target, is_remote_file, explicit_title.as_deref());
        let derived_title = explicit_title
            .clone()
            .unwrap_or_else(|| derive_default_title(&target));
        if is_degenerate_artifact_title(&derived_title) {
            return false;
        }

        if !promote_existing
            && self
                .missing_archive
                .iter()
                .any(|entry| entry.dedup_key == dedup_key)
        {
            return false;
        }
        if promote_existing {
            self.missing_archive
                .retain(|entry| entry.dedup_key != dedup_key);
        }

        let mut evicted_tail = false;
        if !promote_existing
            && reconstructed_wrapped_line
            && let DiscoveredArtifactTarget::FilePath(full_path) = &target
        {
            if let Some(upgraded_tail_idx) = self.items.iter().position(|existing| {
                existing.source > candidate.source
                    && existing.is_remote_file == is_remote_file
                    && existing.host_id == host_id
                    && matches!(
                        &existing.target,
                        DiscoveredArtifactTarget::FilePath(existing_path)
                            if existing_path != full_path
                                && is_wrapped_tail_of(
                                    full_path,
                                    self.raw_layer1_paths
                                        .get(&existing.dedup_key)
                                        .map(String::as_str),
                                )
                    )
            }) && let Some(existing) = self.items.get_mut(upgraded_tail_idx)
            {
                let old_key = std::mem::replace(&mut existing.dedup_key, dedup_key);
                self.raw_layer1_paths.remove(&old_key);
                existing.target = target;
                return true;
            }

            let mut evicted_keys: Vec<String> = Vec::new();
            self.items.retain(|existing| {
                let should_evict = existing.source <= candidate.source
                    && matches!(
                        &existing.target,
                        DiscoveredArtifactTarget::FilePath(existing_path)
                            if existing_path != full_path
                                && is_wrapped_tail_of(
                                    full_path,
                                    self.raw_layer1_paths
                                        .get(&existing.dedup_key)
                                        .map(String::as_str),
                                )
                    );
                if should_evict {
                    evicted_keys.push(existing.dedup_key.clone());
                    false
                } else {
                    true
                }
            });
            for key in evicted_keys {
                self.raw_layer1_paths.remove(&key);
                evicted_tail = true;
            }
        }

        if !promote_existing
            && candidate.source == DiscoveredArtifactSource::Text
            && explicit_title.is_none()
            && let DiscoveredArtifactTarget::RemotePull { host } = &target
            && self.items.iter().any(|existing| {
                (existing.is_explicit_artifact_block()
                    && existing.is_remote_file
                    && existing.host_id == host_id)
                    || matches!(
                        &existing.target,
                        DiscoveredArtifactTarget::RemotePull {
                            host: existing_host
                        } if existing_host.eq_ignore_ascii_case(host)
                    )
            })
        {
            return evicted_tail;
        }

        let matched_idx = self
            .items
            .iter()
            .position(|entry| entry.dedup_key == dedup_key)
            .or_else(|| {
                self.find_cross_target_match(
                    &target,
                    is_remote_file,
                    &host_id,
                    explicit_title.as_deref(),
                )
            });

        if let Some(existing_idx) = matched_idx {
            let mut changed = evicted_tail;
            let mut upgraded_to_file_path = false;
            let mut preserve_existing_seq = false;
            if let Some(existing) = self.items.get_mut(existing_idx) {
                if matches!(existing.target, DiscoveredArtifactTarget::RemotePull { .. })
                    && matches!(target, DiscoveredArtifactTarget::FilePath(_))
                {
                    existing.dedup_key = dedup_key.clone();
                    existing.target = target;
                    existing.kind = candidate.kind;
                    existing.host_id = host_id;
                    existing.is_remote_file = is_remote_file;
                    changed = true;
                    upgraded_to_file_path = true;
                    preserve_existing_seq = candidate.source < existing.source;
                }

                if candidate.source > existing.source {
                    existing.source = candidate.source;
                    existing.title = explicit_title.unwrap_or(derived_title);
                    changed = true;
                } else if candidate.source == existing.source
                    && let Some(title) = explicit_title
                    && existing.title != title
                {
                    existing.title = title;
                    changed = true;
                }
            }

            if upgraded_to_file_path
                && promote_existing
                && matches!(
                    candidate.source,
                    DiscoveredArtifactSource::Text | DiscoveredArtifactSource::ArtifactBlock
                )
                && let Some(raw_path) = raw_file_path
            {
                self.raw_layer1_paths.insert(dedup_key, raw_path);
            }

            if promote_existing && !preserve_existing_seq {
                let already_global_top = existing_idx == 0
                    && self
                        .items
                        .first()
                        .is_some_and(|item| item.last_seen_seq == *next_seq && *next_seq > 0);
                let force_refresh_seq =
                    changed || candidate.source == DiscoveredArtifactSource::ArtifactBlock;
                if !already_global_top || force_refresh_seq {
                    *next_seq = next_seq.saturating_add(1);
                    let mut item = self.items.remove(existing_idx);
                    item.last_seen_seq = *next_seq;
                    self.items.insert(0, item);
                    return true;
                }
            }
            return changed;
        }

        if promote_existing
            && matches!(
                candidate.source,
                DiscoveredArtifactSource::Text | DiscoveredArtifactSource::ArtifactBlock
            )
            && let Some(raw_path) = raw_file_path
        {
            self.raw_layer1_paths.insert(dedup_key.clone(), raw_path);
        }

        *next_seq = next_seq.saturating_add(1);
        let entry = DiscoveredArtifact {
            dedup_key,
            session_id: context.session_id,
            host_id,
            is_remote_file,
            kind: candidate.kind,
            source: candidate.source,
            title: derived_title,
            target,
            last_seen_seq: *next_seq,
        };
        self.items.insert(0, entry);
        if self.items.len() > MAX_ARTIFACTS_PER_SESSION {
            for evicted in self.items.drain(MAX_ARTIFACTS_PER_SESSION..) {
                self.raw_layer1_paths.remove(&evicted.dedup_key);
            }
        }
        true
    }

    /// Finds an existing same-Host remote `FilePath` or explicit-titled `RemotePull` entry referring to the same artifact slug (`#169`).
    fn find_cross_target_match(
        &self,
        target: &DiscoveredArtifactTarget,
        is_remote_file: bool,
        host_id: &HostId,
        explicit_title: Option<&str>,
    ) -> Option<usize> {
        if !is_remote_file {
            return None;
        }
        match target {
            DiscoveredArtifactTarget::RemotePull { .. } => {
                let incoming_slug = safe_artifact_filename(explicit_title?);
                self.items.iter().position(|existing| {
                    existing.is_remote_file
                        && existing.host_id == *host_id
                        && matches!(
                            &existing.target,
                            DiscoveredArtifactTarget::FilePath(existing_path)
                                if file_artifact_matches_slug(
                                    existing_path,
                                    existing
                                        .is_explicit_artifact_block()
                                        .then_some(existing.title.as_str()),
                                    &incoming_slug,
                                )
                        )
                })
            }
            DiscoveredArtifactTarget::FilePath(incoming_path) => {
                self.items.iter().position(|existing| {
                    existing.is_remote_file
                        && existing.host_id == *host_id
                        && matches!(existing.target, DiscoveredArtifactTarget::RemotePull { .. })
                        && existing.is_explicit_artifact_block()
                        && file_artifact_matches_slug(
                            incoming_path,
                            explicit_title,
                            &safe_artifact_filename(&existing.title),
                        )
                })
            }
            DiscoveredArtifactTarget::Url(_) => None,
        }
    }
}

/// Returns `true` when a `FilePath` artifact's stem or explicit title matches a `RemotePull` safe filename slug (`RULE-027`).
fn file_artifact_matches_slug(path: &str, explicit_title: Option<&str>, target_slug: &str) -> bool {
    if normalized_file_stem_slug(path).as_deref() == Some(target_slug) {
        return true;
    }
    explicit_title.is_some_and(|title| safe_artifact_filename(title) == target_slug)
}

/// Normalizes a file path's stem with `safe_artifact_filename`, excluding empty, punctuation-only, and `latest` pointer stems.
fn normalized_file_stem_slug(path: &str) -> Option<String> {
    let stem = Path::new(path).file_stem()?.to_str()?;
    if stem.is_empty()
        || stem.eq_ignore_ascii_case(RESERVED_LATEST_RAW_STEM)
        || !stem.chars().any(|ch| ch.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(safe_artifact_filename(stem))
}

/// Returns `true` when an earlier Layer-1 raw path is a broken wrapped suffix of a Layer-2 reconstructed `full_path`.
fn is_wrapped_tail_of(full_path: &str, raw_layer1_path: Option<&str>) -> bool {
    let Some(raw) = raw_layer1_path else {
        return false;
    };
    if raw.starts_with("./") || raw.starts_with("../") || raw.starts_with("~/") {
        return false;
    }
    full_path.len() > raw.len() && full_path.ends_with(raw)
}

/// ANSI stripping state for `ArtifactStreamScanner` across arbitrary PTY chunk boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum StripState {
    /// Scanning normal visible UTF-8 bytes until `ESC`, `\n`, or `\r`.
    #[default]
    Ground,
    /// Saw `ESC`; waiting for control-sequence introducer byte.
    Escape,
    /// Skipping CSI parameter/intermediate bytes until final byte `0x40..=0x7E`.
    Csi,
    /// Skipping OSC payload bytes until `BEL`, `ST`, `CAN`/`SUB`, or newline.
    Osc,
    /// Saw `ESC` inside an OSC sequence; waiting for `\` (`ST`).
    OscEscape,
    /// Skipping DCS/APC/PM/SOS string control payload until `ST` or `CAN`/`SUB`.
    StringControl,
    /// Saw `ESC` inside a DCS/APC/PM/SOS payload; waiting for `\` (`ST`).
    StringEscape,
    /// Skipping one trailing designation byte for G0..G3 charset sequences (`ESC ( X`).
    Charset,
}

/// Pending `📄 Artifact - <title>` header waiting for its paired target line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingArtifactHeader {
    /// Sanitized title extracted from the `📄 Artifact - <title>` line.
    title: String,
    /// Remaining non-empty lines allowed before abandoning pairing.
    remaining_lines: u8,
}

/// Chunk-safe, NEON-accelerated per-Session streaming scanner for chat Artifacts (`#68`, `#69`).
///
/// Uses `simd::find_any_of_3` for single-pass `ESC`/`LF`/`CR` scanning, `simd::find_outside_csi_params`
/// for vectorized CSI parameter skipping, and `simd::contains_artifact_hint` before exact matchers.
#[derive(Debug, Clone, Default)]
pub struct ArtifactStreamScanner {
    /// Current ANSI escape stripping state preserved across PTY chunk boundaries.
    strip_state: StripState,
    /// Reusable per-line plain-text buffer capped at `MAX_STREAM_LINE_BYTES` (2 KiB).
    line_buffer: Vec<u8>,
    /// `true` once the current line exceeded `MAX_STREAM_LINE_BYTES` until the next delimiter resets it.
    line_truncated: bool,
    /// Active `📄 Artifact - <title>` header awaiting its target on the next 1–2 lines.
    pending_header: Option<PendingArtifactHeader>,
}

impl ArtifactStreamScanner {
    /// Creates a new streaming artifact scanner starting in ground state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw PTY output bytes across chunk boundaries and appends discovered candidates to `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<RawArtifactCandidate>) {
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            match self.strip_state {
                StripState::Ground => {
                    let remaining = &bytes[cursor..];
                    match simd::find_any_of_3(remaining, ASCII_ESC, b'\n', b'\r') {
                        Some(match_offset) => {
                            let delim = remaining[match_offset];
                            if delim == ASCII_ESC {
                                self.append_segment_bounded(&remaining[..match_offset]);
                                self.strip_state = StripState::Escape;
                                cursor += match_offset + 1;
                            } else {
                                if self.line_buffer.is_empty() && !self.line_truncated {
                                    if match_offset > 0 {
                                        let bounded_end = match_offset.min(MAX_STREAM_LINE_BYTES);
                                        process_completed_line(
                                            &remaining[..bounded_end],
                                            &mut self.pending_header,
                                            out,
                                        );
                                    }
                                } else {
                                    self.append_segment_bounded(&remaining[..match_offset]);
                                    self.flush_line(out);
                                }
                                cursor += match_offset + 1;
                                if delim == b'\r' && bytes.get(cursor) == Some(&b'\n') {
                                    cursor += 1;
                                }
                            }
                        }
                        None => {
                            self.append_segment_bounded(remaining);
                            break;
                        }
                    }
                }
                StripState::Csi => {
                    let remaining = &bytes[cursor..];
                    match simd::find_outside_csi_params(remaining) {
                        Some(match_offset) => {
                            cursor += match_offset;
                            self.step_control_byte(bytes[cursor], out);
                            cursor += 1;
                        }
                        None => break,
                    }
                }
                StripState::Osc | StripState::StringControl => {
                    let remaining = &bytes[cursor..];
                    match simd::find_lt_u8(remaining, ASCII_CONTROL_LIMIT) {
                        Some(match_offset) => {
                            cursor += match_offset;
                            self.step_control_byte(bytes[cursor], out);
                            cursor += 1;
                        }
                        None => break,
                    }
                }
                StripState::Escape
                | StripState::OscEscape
                | StripState::StringEscape
                | StripState::Charset => {
                    self.step_control_byte(bytes[cursor], out);
                    cursor += 1;
                }
            }
        }
    }

    /// Flushes any buffered partial line (for example when a Session exits without a trailing newline).
    pub fn flush_pending(&mut self, out: &mut Vec<RawArtifactCandidate>) {
        self.flush_line(out);
    }

    /// Appends a `\r`-free visible byte slice into `self.line_buffer`, bounding growth at `MAX_STREAM_LINE_BYTES`.
    fn append_segment_bounded(&mut self, slice: &[u8]) {
        if self.line_truncated || slice.is_empty() {
            return;
        }
        let Some(remaining_cap) = MAX_STREAM_LINE_BYTES.checked_sub(self.line_buffer.len()) else {
            self.line_truncated = true;
            return;
        };
        if slice.len() <= remaining_cap {
            self.line_buffer.extend_from_slice(slice);
        } else {
            self.line_buffer.extend_from_slice(&slice[..remaining_cap]);
            self.line_truncated = true;
        }
    }

    /// Advances the ANSI escape stripper by one control byte, inserting line/space boundaries on CSI cursor moves.
    fn step_control_byte(&mut self, byte: u8, out: &mut Vec<RawArtifactCandidate>) {
        match self.strip_state {
            StripState::Ground => {}
            StripState::Escape => {
                self.enter_escape(byte);
            }
            StripState::Csi => {
                if (CSI_FINAL_MIN..=CSI_FINAL_MAX).contains(&byte) {
                    self.strip_state = StripState::Ground;
                    match byte {
                        b'H' | b'f' | b'A' | b'B' | b'E' | b'F' | b'd' => {
                            self.flush_line(out);
                        }
                        b'C' | b'G'
                            if !self.line_buffer.is_empty()
                                && self.line_buffer.last() != Some(&b' ') =>
                        {
                            self.append_segment_bounded(b" ");
                        }
                        _ => {}
                    }
                } else if byte == ASCII_ESC {
                    self.strip_state = StripState::Escape;
                } else if byte == b'\n' {
                    self.strip_state = StripState::Ground;
                    self.flush_line(out);
                } else {
                    self.strip_state = StripState::Ground;
                }
            }
            StripState::Osc => match byte {
                ASCII_BEL | ASCII_CAN | ASCII_SUB => self.strip_state = StripState::Ground,
                ASCII_ESC => self.strip_state = StripState::OscEscape,
                b'\n' => {
                    self.strip_state = StripState::Ground;
                    self.flush_line(out);
                }
                _ => {}
            },
            StripState::OscEscape => {
                if byte == b'\\' {
                    self.strip_state = StripState::Ground;
                } else {
                    self.enter_escape(byte);
                }
            }
            StripState::StringControl => match byte {
                ASCII_CAN | ASCII_SUB => self.strip_state = StripState::Ground,
                ASCII_ESC => self.strip_state = StripState::StringEscape,
                _ => {}
            },
            StripState::StringEscape => {
                if byte == b'\\' {
                    self.strip_state = StripState::Ground;
                } else {
                    self.enter_escape(byte);
                }
            }
            StripState::Charset => {
                self.strip_state = StripState::Ground;
            }
        }
    }

    /// Dispatches the byte immediately following `ESC` into the matching escape sub-state.
    fn enter_escape(&mut self, byte: u8) {
        self.strip_state = match byte {
            b'[' => StripState::Csi,
            b']' => StripState::Osc,
            b'P' | b'_' | b'^' | b'X' => StripState::StringControl,
            b'(' | b')' | b'*' | b'+' => StripState::Charset,
            ASCII_ESC => StripState::Escape,
            _ => StripState::Ground,
        };
    }

    /// Fast-filters and parses the completed line in place, clearing `self.line_buffer` while retaining its allocation.
    fn flush_line(&mut self, out: &mut Vec<RawArtifactCandidate>) {
        if self.line_buffer.is_empty() {
            self.line_truncated = false;
            return;
        }
        process_completed_line(&self.line_buffer, &mut self.pending_header, out);
        self.line_buffer.clear();
        self.line_truncated = false;
    }
}

/// Fast-filters and parses one completed plain-text line slice into `out`, updating `pending_header` (`RULE-027`).
fn process_completed_line(
    line: &[u8],
    pending_header: &mut Option<PendingArtifactHeader>,
    out: &mut Vec<RawArtifactCandidate>,
) {
    if line.is_empty() {
        return;
    }
    if pending_header.is_some() || line_may_contain_artifact(line) {
        let text = String::from_utf8_lossy(line);
        extract_artifacts_from_line(&text, pending_header, out);
    }
}

/// Zero-allocation NEON-gated pre-filter rejecting terminal lines that cannot contain HTML artifacts, Antigravity brain Markdown artifacts, claude.ai artifact URLs, or `artifact.sh` blocks.
pub fn line_may_contain_artifact(line: &[u8]) -> bool {
    if !simd::contains_artifact_hint(line) {
        return false;
    }
    contains_bytes(line, b"Artifact -")
        || contains_ascii_ignore_case(line, b"artifact pull")
        || contains_ascii_ignore_case(line, b"artifact.sh pull")
        || contains_ascii_ignore_case(line, b"claude.ai/artifact/")
        || contains_html_extension_hint(line)
        || (contains_ascii_ignore_case(line, b".gemini/antigravity-cli/brain/")
            && contains_md_extension_hint(line))
}

/// Parses an OSC 8 hyperlink URI into a `RawArtifactCandidate`, accepting HTML or Antigravity brain Markdown `file://` targets and claude.ai artifact URLs.
pub(crate) fn parse_osc8_artifact_candidate(uri: &str) -> Option<RawArtifactCandidate> {
    let trimmed = uri.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ARTIFACT_TARGET_BYTES {
        return None;
    }
    if let Some(url) = claude_artifact_url(trimmed) {
        return Some(RawArtifactCandidate {
            kind: DiscoveredArtifactKind::Url,
            source: DiscoveredArtifactSource::Osc8,
            title: None,
            target: DiscoveredArtifactTarget::Url(url),
        });
    }
    let (path, kind) = file_url_to_auto_discovered_artifact_path(trimmed)?;
    Some(RawArtifactCandidate {
        kind,
        source: DiscoveredArtifactSource::Osc8,
        title: None,
        target: DiscoveredArtifactTarget::FilePath(path),
    })
}

/// Layer 2 viewport scanner extracting soft-wrapped logical-line HTML artifacts from a dirty active `TerminalSnapshot`.
///
/// Each tuple pairs the candidate with whether its originating logical line spanned multiple wrapped terminal rows.
pub(crate) fn scan_snapshot_wrapped_artifacts(
    snapshot: &TerminalSnapshot,
    out: &mut Vec<(RawArtifactCandidate, bool)>,
) {
    let row_count = snapshot.row_count();
    if row_count == 0 {
        return;
    }
    let mut pending_header: Option<PendingArtifactHeader> = None;
    let mut logical_line = String::with_capacity(usize::from(snapshot.cols));
    let mut line_was_wrapped = false;
    let mut line_candidates = Vec::new();

    for row_index in 0..row_count {
        let Some(cells) = snapshot.row_cells(row_index) else {
            break;
        };
        let Some(meta) = snapshot.row_meta(row_index) else {
            break;
        };
        for cell in cells {
            if cell.display_width == 0 {
                continue;
            }
            snapshot.push_cell_text(cell, &mut logical_line);
        }

        let joins_next = row_index + 1 < row_count && meta.wrapped;
        if joins_next {
            line_was_wrapped = true;
            continue;
        }
        let trimmed = logical_line.trim_end_matches(' ');
        if !trimmed.is_empty()
            && (pending_header.is_some() || line_may_contain_artifact(trimmed.as_bytes()))
        {
            line_candidates.clear();
            extract_artifacts_from_line(trimmed, &mut pending_header, &mut line_candidates);
            for candidate in line_candidates.drain(..) {
                out.push((candidate, line_was_wrapped));
            }
        }
        logical_line.clear();
        line_was_wrapped = false;
    }
}

/// Normalizes leading `$HOME/` or `${HOME}/` prefixes into `~/` so home paths are never joined onto a working directory (`RULE-027`).
pub fn normalize_home_env_prefix(raw_path: &str) -> Cow<'_, str> {
    if let Some(rest) = raw_path.strip_prefix("$HOME/") {
        return Cow::Owned(format!("~/{rest}"));
    }
    if let Some(rest) = raw_path.strip_prefix("${HOME}/") {
        return Cow::Owned(format!("~/{rest}"));
    }
    Cow::Borrowed(raw_path)
}

/// Returns `true` when `path` carries an HTML artifact extension (`.html` or `.htm`, case-insensitive) (`RULE-027`).
pub fn is_html_artifact_file(path: &Path) -> bool {
    path.extension()
        .and_then(|val| val.to_str())
        .is_some_and(|ext| classify_renderable_extension(ext) == Some(RenderableFileCategory::Html))
}

/// Returns `true` when `raw_path` (with optional `:line[:col]` suffix) is a valid renderable artifact file path (`RULE-027`).
pub fn is_renderable_artifact_path_candidate(raw_path: &str) -> bool {
    normalize_renderable_artifact_path(raw_path).is_some()
}

/// Normalizes a renderable artifact file path (stripping optional `:line[:col]` and normalizing `$HOME/`), rejecting placeholders, `~otheruser/`, `~//`, and non-renderable extensions (`RULE-027`).
pub fn normalize_renderable_artifact_path(raw_path: &str) -> Option<String> {
    let trimmed_raw = raw_path.trim();
    let normalized_home = normalize_home_env_prefix(trimmed_raw);
    let trimmed = normalized_home.as_ref();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ARTIFACT_TARGET_BYTES
        || trimmed.contains("://")
        || trimmed.contains("...")
        || trimmed.contains('\u{2026}')
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | '*' | '?' | '"'))
    {
        return None;
    }
    if trimmed.starts_with('~') && !trimmed.starts_with("~/") {
        return None;
    }
    if trimmed.starts_with("~//") {
        return None;
    }
    let (base_path, _) = split_path_line_col_suffix(trimmed);
    if base_path.is_empty() || !is_renderable_artifact_file(Path::new(base_path)) {
        return None;
    }
    Some(base_path.to_string())
}

/// Normalizes an HTML-only auto-discovered artifact file path, rejecting non-HTML extensions, host/port prefixes, `git diff` `a/`/`b/` pseudo-paths, and bogus single-segment root fragments (`RULE-027`).
pub fn normalize_html_artifact_path(raw_path: &str) -> Option<String> {
    let normalized = normalize_renderable_artifact_path(raw_path)?;
    if !is_html_artifact_file(Path::new(&normalized))
        || has_host_or_scheme_colon_prefix(&normalized)
        || is_git_diff_pseudo_path(&normalized)
        || is_single_segment_root_path(&normalized)
    {
        return None;
    }
    Some(normalized)
}

/// Converts a `file://` URL into a local filesystem path when it targets a renderable artifact extension (`RULE-027`).
pub fn file_url_to_renderable_path(uri: &str) -> Option<String> {
    let rest = strip_ascii_prefix_ignore_case(uri.trim(), "file://")?;
    let raw_path = if rest.starts_with('/') {
        rest
    } else {
        let _local_rest = strip_ascii_prefix_ignore_case(rest, "localhost/")?;
        rest.get("localhost".len()..)?
    };
    let path_without_query = raw_path.split(['?', '#']).next().unwrap_or(raw_path);
    let decoded = percent_decode_path(path_without_query, uri).ok()?;
    if decoded.is_empty() || decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }
    normalize_renderable_artifact_path(&decoded)
}

/// Returns `true` when `path` is a `.md` file under an Antigravity brain directory (`/.gemini/antigravity-cli/brain/`) without `..` traversal segments (`RULE-027`).
pub fn is_brain_markdown_artifact_path(path: &str) -> bool {
    let is_md = Path::new(path)
        .extension()
        .and_then(|val| val.to_str())
        .is_some_and(|ext| {
            classify_renderable_extension(ext) == Some(RenderableFileCategory::Markdown)
        });
    is_md
        && contains_ascii_ignore_case(path.as_bytes(), b"/.gemini/antigravity-cli/brain/")
        && !path.split('/').any(|segment| segment == "..")
}

/// Classifies a normalized path eligible for automatic discovery (`Html` or Antigravity brain `Markdown`).
fn classify_auto_discovered_file_path(path: &str) -> Option<DiscoveredArtifactKind> {
    if is_html_artifact_file(Path::new(path)) {
        Some(DiscoveredArtifactKind::Html)
    } else if is_brain_markdown_artifact_path(path) {
        Some(DiscoveredArtifactKind::Markdown)
    } else {
        None
    }
}

/// Normalizes an auto-discovered HTML or Antigravity brain Markdown file path along with its `DiscoveredArtifactKind`.
fn normalize_auto_discovered_artifact_path(
    raw_path: &str,
) -> Option<(String, DiscoveredArtifactKind)> {
    let normalized = normalize_renderable_artifact_path(raw_path)?;
    let kind = classify_auto_discovered_file_path(&normalized)?;
    if has_host_or_scheme_colon_prefix(&normalized)
        || is_git_diff_pseudo_path(&normalized)
        || is_single_segment_root_path(&normalized)
    {
        return None;
    }
    Some((normalized, kind))
}

/// Converts a `file://` URL into a local filesystem path and kind when it targets an auto-discovered HTML or Antigravity brain Markdown artifact.
fn file_url_to_auto_discovered_artifact_path(
    uri: &str,
) -> Option<(String, DiscoveredArtifactKind)> {
    let path = file_url_to_renderable_path(uri)?;
    let kind = classify_auto_discovered_file_path(&path)?;
    if is_single_segment_root_path(&path) {
        return None;
    }
    Some((path, kind))
}

/// Converts a `file://` URL into a local filesystem path when it targets an HTML artifact file (`RULE-027`).
pub fn file_url_to_html_path(uri: &str) -> Option<String> {
    let path = file_url_to_renderable_path(uri)?;
    if !is_html_artifact_file(Path::new(&path)) || is_single_segment_root_path(&path) {
        return None;
    }
    Some(path)
}

/// Resolves a relative artifact path against `working_directory` without disk I/O, preserving absolute, `~/`, and `$HOME/`/`${HOME}/` paths.
pub fn resolve_relative_artifact_path(path: &str, working_directory: Option<&str>) -> String {
    let normalized = normalize_home_env_prefix(path.trim());
    let trimmed = normalized.as_ref();
    if trimmed.starts_with('/') || trimmed.starts_with("~/") {
        return trimmed.to_string();
    }
    let Some(cwd) = working_directory
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
    else {
        return trimmed.to_string();
    };

    let mut segments: Vec<&str> = Vec::new();
    let is_absolute = cwd.starts_with('/');
    for segment in cwd.split('/').chain(trimmed.split('/')) {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.last().is_some_and(|prev| *prev != "..") {
                    segments.pop();
                } else if !is_absolute {
                    segments.push("..");
                }
            }
            other => segments.push(other),
        }
    }
    if is_absolute {
        format!("/{}", segments.join("/"))
    } else {
        segments.join("/")
    }
}

/// Returns `true` for relative `git diff` pseudo-paths (`a/...` or `b/...`) that never exist at the repo root.
fn is_git_diff_pseudo_path(path: &str) -> bool {
    path.starts_with("a/") || path.starts_with("b/")
}

/// Returns `true` when a relative path's first segment contains `:` (e.g. `localhost:3000/index.html`, `127.0.0.1:8080/a.html`, `devbox:~/a.html`).
fn has_host_or_scheme_colon_prefix(path: &str) -> bool {
    if path.starts_with('/')
        || path.starts_with("~/")
        || path.starts_with("./")
        || path.starts_with("../")
    {
        return false;
    }
    path.split('/')
        .next()
        .is_some_and(|first| first.contains(':'))
}

/// Returns `true` for bogus single-segment root paths such as `/report.html` produced by TUI line-wraps.
fn is_single_segment_root_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let mut segment_count = 0usize;
    for segment in rest.split('/') {
        if !segment.is_empty() && segment != "." {
            segment_count += 1;
            if segment_count >= 2 {
                return false;
            }
        }
    }
    true
}

/// Extracts artifacts from a single stripped logical line, updating `pending_header` for two-line `artifact.sh` blocks.
fn extract_artifacts_from_line(
    line: &str,
    pending_header: &mut Option<PendingArtifactHeader>,
    out: &mut Vec<RawArtifactCandidate>,
) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }

    if let Some(header_title) = parse_artifact_block_header(trimmed) {
        *pending_header = Some(PendingArtifactHeader {
            title: header_title,
            remaining_lines: PENDING_ARTIFACT_HEADER_MAX_LINES,
        });
        return;
    }

    if let Some(header) = pending_header.clone() {
        if let Some(paired) = parse_artifact_block_target(trimmed, &header.title) {
            *pending_header = None;
            out.push(paired);
            return;
        }
        if header.remaining_lines <= 1 {
            *pending_header = None;
        } else {
            *pending_header = Some(PendingArtifactHeader {
                title: header.title,
                remaining_lines: header.remaining_lines - 1,
            });
        }
    }

    if let Some(host) = parse_artifact_pull_command(trimmed) {
        out.push(RawArtifactCandidate {
            kind: DiscoveredArtifactKind::RemotePull,
            source: DiscoveredArtifactSource::Text,
            title: None,
            target: DiscoveredArtifactTarget::RemotePull { host },
        });
        return;
    }

    extract_inline_tokens(trimmed, out);
}

/// Parses an explicit `📄 Artifact - <title>` header line emitted by `artifact.sh` or an agent reply.
///
/// Requires `📄` when preceded by list bullets (`-`, `*`, `•`) so plain markdown items such as
/// `- Artifact - notes` never hijack the next URL or path.
fn parse_artifact_block_header(trimmed: &str) -> Option<String> {
    let marker_idx = trimmed.find("Artifact -")?;
    let prefix = &trimmed[..marker_idx];
    let has_document_emoji = prefix.contains('\u{1F4C4}');
    let valid_prefix = if has_document_emoji {
        prefix.chars().all(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '\u{1F4C4}' | '\u{FE0F}' | '│' | '|' | '>' | '•' | '-' | '*'
                )
        })
    } else {
        prefix
            .chars()
            .all(|ch| ch.is_whitespace() || matches!(ch, '│' | '|' | '>'))
    };
    if !valid_prefix {
        return None;
    }
    let after_marker = &trimmed[marker_idx + "Artifact -".len()..];
    if !after_marker.is_empty() && !after_marker.starts_with(char::is_whitespace) {
        return None;
    }
    sanitize_title(after_marker)
}

/// Parses the paired HTML or `artifact pull` target line following a `📄 Artifact - <title>` header.
fn parse_artifact_block_target(trimmed: &str, title: &str) -> Option<RawArtifactCandidate> {
    let cleaned = strip_leading_quote_chrome(trimmed);

    if let Some(host) = parse_artifact_pull_command(cleaned) {
        return Some(RawArtifactCandidate {
            kind: DiscoveredArtifactKind::RemotePull,
            source: DiscoveredArtifactSource::ArtifactBlock,
            title: Some(title.to_string()),
            target: DiscoveredArtifactTarget::RemotePull { host },
        });
    }

    if let Some(open_arg) = strip_opener_command(cleaned)
        && let Some((path, kind)) = file_url_to_auto_discovered_artifact_path(open_arg)
            .or_else(|| parse_opener_artifact_path_argument(open_arg))
    {
        return Some(RawArtifactCandidate {
            kind,
            source: DiscoveredArtifactSource::ArtifactBlock,
            title: Some(title.to_string()),
            target: DiscoveredArtifactTarget::FilePath(path),
        });
    }

    let mut inline = Vec::new();
    extract_inline_tokens(cleaned, &mut inline);
    let mut first = inline.into_iter().next()?;
    first.source = DiscoveredArtifactSource::ArtifactBlock;
    first.title = Some(title.to_string());
    Some(first)
}

/// Strips optional leading chat/quote/box/code prefixes from a target line.
fn strip_leading_quote_chrome(text: &str) -> &str {
    text.trim_start_matches(|ch: char| {
        ch.is_whitespace() || matches!(ch, '│' | '|' | '>' | '•' | '$' | '`' | '"' | '\'')
    })
}

/// Strips a leading `open ` or `xdg-open ` command prefix, returning the raw target argument.
fn strip_opener_command(text: &str) -> Option<&str> {
    if let Some(rest) = text.strip_prefix("open ") {
        return Some(rest.trim());
    }
    if let Some(rest) = text.strip_prefix("xdg-open ") {
        return Some(rest.trim());
    }
    None
}

/// Parses a quoted or unquoted auto-discovered artifact path or `file://` argument following `open` / `xdg-open` inside an Artifact block.
fn parse_opener_artifact_path_argument(raw: &str) -> Option<(String, DiscoveredArtifactKind)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if let Some(quoted) = trimmed.strip_prefix('"') {
        quoted.split('"').next()?
    } else if let Some(quoted) = trimmed.strip_prefix('\'') {
        quoted.split('\'').next()?
    } else {
        trimmed
            .split_whitespace()
            .next()?
            .trim_end_matches(['`', '"', '\'', ',', ';'])
    };
    file_url_to_auto_discovered_artifact_path(candidate)
        .or_else(|| normalize_auto_discovered_artifact_path(candidate))
}

/// Parses `artifact pull <host>` or `artifact.sh pull <host>` (including backticked snippets), rejecting placeholder hosts like `<host>`.
fn parse_artifact_pull_command(text: &str) -> Option<String> {
    let cleaned = strip_leading_quote_chrome(text);
    let rest = strip_ascii_prefix_ignore_case(cleaned, "artifact pull ")
        .or_else(|| strip_ascii_prefix_ignore_case(cleaned, "artifact.sh pull "))?;
    let host = rest
        .split_whitespace()
        .next()?
        .trim_matches(['`', '"', '\'', '.', ',', ';', ')']);
    if is_valid_pull_host(host) {
        Some(host.to_string())
    } else {
        None
    }
}

/// Validates a remote SSH host alias extracted from `artifact pull <host>`.
fn is_valid_pull_host(host: &str) -> bool {
    if host.is_empty() || host.len() > MAX_PULL_HOST_BYTES || host.contains("...") {
        return false;
    }
    let mut chars = host.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// Extracts all HTML `file://` URLs and HTML file paths (including inline quoted paths with spaces and shell-quoted `"$HOME"/...`) from a line.
fn extract_inline_tokens(line: &str, out: &mut Vec<RawArtifactCandidate>) {
    let bytes = line.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= bytes.len() {
            break;
        }
        let mut quote_pos = cursor;
        while quote_pos < bytes.len() && matches!(bytes[quote_pos], b'(' | b'[' | b'{' | b'<') {
            quote_pos += 1;
        }
        if quote_pos < bytes.len()
            && (bytes[quote_pos] == b'"' || bytes[quote_pos] == b'\'')
            && let Some(rel_end) = bytes[quote_pos + 1..]
                .iter()
                .position(|&byte| byte == bytes[quote_pos])
        {
            let inner = &line[quote_pos + 1..quote_pos + 1 + rel_end];
            let after_quote = quote_pos + rel_end + 2;
            if after_quote < bytes.len()
                && !bytes[after_quote].is_ascii_whitespace()
                && !matches!(
                    bytes[after_quote],
                    b')' | b']' | b'}' | b'>' | b',' | b';' | b'.' | b':' | b'!' | b'?'
                )
            {
                let mut tail_end = after_quote;
                while tail_end < bytes.len() && !bytes[tail_end].is_ascii_whitespace() {
                    if (bytes[tail_end] == b'"' || bytes[tail_end] == b'\'')
                        && let Some(seg_end) = bytes[tail_end + 1..]
                            .iter()
                            .position(|&byte| byte == bytes[tail_end])
                    {
                        tail_end += seg_end + 2;
                        continue;
                    }
                    tail_end += 1;
                }
                let combined = strip_shell_quotes_concat(&line[quote_pos..tail_end]);
                extract_quoted_or_inline_segment(&combined, out);
                cursor = tail_end;
                continue;
            }
            extract_quoted_or_inline_segment(inner, out);
            cursor = after_quote;
            continue;
        }
        let token_start = cursor;
        while cursor < bytes.len() && !bytes[cursor].is_ascii_whitespace() {
            if (bytes[cursor] == b'"' || bytes[cursor] == b'\'')
                && cursor > token_start
                && bytes[cursor - 1] == b'='
                && let Some(rel_end) = bytes[cursor + 1..]
                    .iter()
                    .position(|&byte| byte == bytes[cursor])
            {
                cursor += rel_end + 2;
                continue;
            }
            cursor += 1;
        }
        let token = &line[token_start..cursor];
        extract_html_from_unquoted_token(token, out);
    }
}

/// Concatenates adjacent quoted and unquoted shell word fragments such as `"$HOME"/'context/artifacts/a.html'`.
fn strip_shell_quotes_concat(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut active_quote: Option<char> = None;
    for ch in word.chars() {
        match active_quote {
            Some(q) if ch == q => active_quote = None,
            Some(_) => out.push(ch),
            None if ch == '"' || ch == '\'' => active_quote = Some(ch),
            None => out.push(ch),
        }
    }
    out
}

/// Extracts an HTML path from a quoted segment (supporting paths with spaces when explicitly rooted) or falls back to inner whitespace tokens.
fn extract_quoted_or_inline_segment(inner: &str, out: &mut Vec<RawArtifactCandidate>) {
    let trimmed = inner.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ARTIFACT_TARGET_BYTES
        || is_git_diff_pseudo_path(trimmed)
    {
        return;
    }
    if let Some((path, kind)) = file_url_to_auto_discovered_artifact_path(trimmed) {
        out.push(RawArtifactCandidate {
            kind,
            source: DiscoveredArtifactSource::Text,
            title: None,
            target: DiscoveredArtifactTarget::FilePath(path),
        });
        return;
    }
    if !trimmed.contains("://") {
        let has_whitespace = trimmed.chars().any(char::is_whitespace);
        if !has_whitespace {
            extract_html_from_unquoted_token(trimmed, out);
            return;
        }
        if has_explicit_path_prefix(trimmed)
            && let Some((path, kind)) = normalize_auto_discovered_artifact_path(trimmed)
        {
            out.push(RawArtifactCandidate {
                kind,
                source: DiscoveredArtifactSource::Text,
                title: None,
                target: DiscoveredArtifactTarget::FilePath(path),
            });
            return;
        }
    }
    for token in trimmed.split_whitespace() {
        extract_html_from_unquoted_token(token, out);
    }
}

/// Returns `true` when `path` starts with an explicit filesystem prefix suitable for quoted paths containing spaces.
fn has_explicit_path_prefix(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("~/")
        || path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with("$HOME/")
        || path.starts_with("${HOME}/")
}

/// Extracts HTML `file://` URLs, claude.ai artifact URLs, or HTML file paths from a single whitespace-delimited token, ignoring other `http(s)://` URLs.
fn extract_html_from_unquoted_token(token: &str, out: &mut Vec<RawArtifactCandidate>) {
    if token.len() > MAX_ARTIFACT_TARGET_BYTES {
        return;
    }
    if let Some((lhs, rhs_raw)) = token.split_once('=')
        && !lhs.contains('/')
    {
        let rhs = rhs_raw.trim_end_matches([',', ';', '.', ')', ']', '}', '>', '!', '?']);
        if rhs.len() >= 2
            && ((rhs.starts_with('"') && rhs.ends_with('"'))
                || (rhs.starts_with('\'') && rhs.ends_with('\'')))
        {
            extract_quoted_or_inline_segment(&rhs[1..rhs.len() - 1], out);
            return;
        }
    }
    if token.contains("://") {
        extract_file_urls_from_token(token, out);
        return;
    }
    if let Some((path, kind)) = extract_html_path_from_token(token) {
        out.push(RawArtifactCandidate {
            kind,
            source: DiscoveredArtifactSource::Text,
            title: None,
            target: DiscoveredArtifactTarget::FilePath(path),
        });
    }
}

/// Extracts HTML `file://` and claude.ai artifact URLs embedded in `token` while skipping other `http://` and `https://` URLs (`RULE-027`, `#372`).
///
/// Saturates cursor advancement at `usize::MAX` because the loop condition exits immediately at `token.len()` (`PROG-072`).
fn extract_file_urls_from_token(token: &str, out: &mut Vec<RawArtifactCandidate>) {
    let mut search_from = 0usize;
    while search_from < token.len() {
        let Some(scheme_start) = find_next_url_scheme(token, search_from) else {
            break;
        };
        let Some(candidate_slice) = token.get(scheme_start..) else {
            break;
        };
        let raw_end_rel = scan_url_end(candidate_slice);
        let Some(raw_candidate) = candidate_slice.get(..raw_end_rel) else {
            break;
        };
        if !raw_candidate.contains("...") && !raw_candidate.contains('\u{2026}') {
            let trimmed_url = trim_trailing_url_punctuation(raw_candidate);
            if !trimmed_url.is_empty()
                && trimmed_url.len() <= MAX_ARTIFACT_TARGET_BYTES
                && let Some((path, kind)) = file_url_to_auto_discovered_artifact_path(trimmed_url)
            {
                out.push(RawArtifactCandidate {
                    kind,
                    source: DiscoveredArtifactSource::Text,
                    title: None,
                    target: DiscoveredArtifactTarget::FilePath(path),
                });
            } else if let Some(url) = claude_artifact_url(trimmed_url) {
                out.push(RawArtifactCandidate {
                    kind: DiscoveredArtifactKind::Url,
                    source: DiscoveredArtifactSource::Text,
                    title: None,
                    target: DiscoveredArtifactTarget::Url(url),
                });
            }
        }
        let advance = raw_end_rel.max(1);
        search_from = scheme_start.saturating_add(advance);
    }
}

/// Returns the canonical URL when `url` is exactly `https://claude.ai/artifact/<id>` with a full-length alphanumeric id and optional trailing `/`.
///
/// shortcut: the id length is taken from observed publish results, so a hard-wrapped, cut-off id is rejected; widen it if claude.ai changes its id format.
fn claude_artifact_url(url: &str) -> Option<String> {
    let id = strip_ascii_prefix_ignore_case(url, CLAUDE_ARTIFACT_URL_PREFIX)?.trim_end_matches('/');
    (id.len() == CLAUDE_ARTIFACT_ID_LEN && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then(|| format!("{CLAUDE_ARTIFACT_URL_PREFIX}{id}"))
}

/// Extracts an auto-discovered HTML or Antigravity brain Markdown artifact file path from `token` (including Markdown `[label](path)` links and `$HOME/` paths), reusing `selection.rs` helpers (`RULE-027`).
fn extract_html_path_from_token(token: &str) -> Option<(String, DiscoveredArtifactKind)> {
    let raw_slice = if let Some((_, markdown_target)) = token.rsplit_once("](") {
        markdown_target
    } else if let Some((lhs, rhs)) = token.split_once('=')
        && !lhs.contains('/')
    {
        rhs
    } else {
        token
    };
    let (trimmed, _, _) = trim_path_wrappers(raw_slice, 0)?;
    let home_normalized = normalize_home_env_prefix(trimmed);
    if !is_likely_file_path(home_normalized.as_ref()) {
        return None;
    }
    normalize_auto_discovered_artifact_path(home_normalized.as_ref())
}

/// Computes the stored filename stem for a `📄 Artifact - <title>` block matching `~/context/harness/tools/artifact/artifact.sh` `safe_name()` (`RULE-027`).
///
/// Mirrors `tr 'A-Z' 'a-z' | tr -cs 'a-z0-9' '-' | cut -c1-40 | sed 's/^-*//; s/-*$//'`,
/// returning `"artifact"` when empty and `"latest-artifact"` when equal to `"latest"`.
pub fn safe_artifact_filename(title: &str) -> String {
    let mut collapsed = String::with_capacity(title.len().min(MAX_SAFE_ARTIFACT_FILENAME_CHARS));
    let mut prev_was_dash = false;
    for ch in title.chars() {
        if collapsed.len() >= MAX_SAFE_ARTIFACT_FILENAME_CHARS {
            break;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            collapsed.push(lower);
            prev_was_dash = false;
        } else if !prev_was_dash {
            collapsed.push('-');
            prev_was_dash = true;
        }
    }
    let trimmed = collapsed.trim_matches('-');
    match trimmed {
        "" => FALLBACK_SAFE_ARTIFACT_FILENAME.to_string(),
        RESERVED_LATEST_RAW_STEM => RESERVED_LATEST_ARTIFACT_FILENAME.to_string(),
        other => other.to_string(),
    }
}

/// Computes a stable deduplication key for a normalized target.
fn compute_dedup_key(
    target: &DiscoveredArtifactTarget,
    is_remote_file: bool,
    explicit_title: Option<&str>,
) -> String {
    match target {
        DiscoveredArtifactTarget::Url(url) => normalize_url_dedup_key(url),
        DiscoveredArtifactTarget::FilePath(path) => {
            if !is_remote_file
                && path.starts_with("~/")
                && let Ok(expanded) = expand_tilde_path(path)
            {
                return format!("file:{}", expanded.to_string_lossy());
            }
            format!("file:{path}")
        }
        DiscoveredArtifactTarget::RemotePull { host } => {
            let host_lower = host.to_ascii_lowercase();
            match explicit_title {
                Some(title) => format!("pull:{host_lower}:{}", safe_artifact_filename(title)),
                None => format!("pull:{host_lower}"),
            }
        }
    }
}

/// Normalizes scheme and host casing plus bare-origin trailing slash so equivalent URLs deduplicate cleanly.
fn normalize_url_dedup_key(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let scheme = url[..scheme_end].to_ascii_lowercase();
    let rest = &url[scheme_end + "://".len()..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest[..authority_end].to_ascii_lowercase();
    let tail = &rest[authority_end..];
    let normalized_tail = if tail == "/" { "" } else { tail };
    format!("{scheme}://{authority}{normalized_tail}")
}

/// Returns `true` when an artifact title is empty, whitespace-only, or composed solely of dot/ellipsis placeholders (`RULE-027`).
pub fn is_degenerate_artifact_title(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.is_empty()
        || trimmed
            .chars()
            .all(|ch| ch.is_whitespace() || matches!(ch, '.' | '\u{2026}' | '\u{00B7}'))
}

/// Trims control characters and caps display title length to `MAX_ARTIFACT_TITLE_CHARS`, rejecting degenerate dot-only titles.
fn sanitize_title(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_ARTIFACT_TITLE_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if is_degenerate_artifact_title(trimmed) {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Derives a concise display title when no explicit `📄 Artifact - <title>` header was provided.
fn derive_default_title(target: &DiscoveredArtifactTarget) -> String {
    match target {
        DiscoveredArtifactTarget::Url(url) => {
            let without_scheme = strip_http_scheme_prefix(url).unwrap_or(url);
            let trimmed = without_scheme.trim_end_matches('/');
            let display: String = trimmed.chars().take(MAX_ARTIFACT_TITLE_CHARS).collect();
            if display.is_empty() {
                url.clone()
            } else {
                display
            }
        }
        DiscoveredArtifactTarget::FilePath(path) => Path::new(path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !is_degenerate_artifact_title(stem))
            .or_else(|| {
                Path::new(path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| !is_degenerate_artifact_title(name))
            })
            .map_or_else(|| path.clone(), ToOwned::to_owned),
        DiscoveredArtifactTarget::RemotePull { host } => format!("Remote artifact ({host})"),
    }
}

/// Allocation-free exact byte substring search.
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Allocation-free ASCII case-insensitive byte substring search.
fn contains_ascii_ignore_case(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return false;
    }
    haystack
        .windows(needle_lower.len())
        .any(|window| window.eq_ignore_ascii_case(needle_lower))
}

/// Allocation-free NEON pre-filter scanning for `.htm` / `.html` extensions (case-insensitive).
fn contains_html_extension_hint(line: &[u8]) -> bool {
    let mut cursor = 0usize;
    while let Some(rel_dot) = simd::find_byte(&line[cursor..], b'.') {
        let ext_start = cursor + rel_dot + 1;
        let tail = &line[ext_start..];
        if tail.len() >= 3 && tail[..3].eq_ignore_ascii_case(b"htm") {
            let after = if tail.len() >= 4 && tail[3].eq_ignore_ascii_case(&b'l') {
                tail.get(4)
            } else {
                tail.get(3)
            };
            if after.is_none_or(|byte| !byte.is_ascii_alphanumeric()) {
                return true;
            }
        }
        cursor = ext_start;
    }
    false
}

/// Allocation-free NEON pre-filter scanning for `.md` extensions (case-insensitive).
fn contains_md_extension_hint(line: &[u8]) -> bool {
    let mut cursor = 0usize;
    while let Some(rel_dot) = simd::find_byte(&line[cursor..], b'.') {
        let ext_start = cursor + rel_dot + 1;
        let tail = &line[ext_start..];
        if tail.len() >= 2
            && tail[..2].eq_ignore_ascii_case(b"md")
            && tail.get(2).is_none_or(|byte| !byte.is_ascii_alphanumeric())
        {
            return true;
        }
        cursor = ext_start;
    }
    false
}
