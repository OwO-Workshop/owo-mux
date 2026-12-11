use super::*;

/// Provider-isolated quota payload stored per `(HostId, QuotaProvider)` in the Bottom Status Bar cache.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum CachedQuotaPayload {
    /// Single-pool TSV usage cache (`QuotaProvider::Claude` or `QuotaProvider::Codex`).
    Single(UsageCacheState),
    /// Multi-pool `agy usage --json` snapshot (`QuotaProvider::Antigravity`).
    Antigravity(Option<AgyQuotaSnapshot>),
}

/// Cached per-`(HostId, QuotaProvider)` agent usage reading, poll throttle timestamp, and staleness tracking powering the Bottom Status Bar.
pub(super) struct CachedHostUsage {
    /// Latest provider-isolated quota payload (retained across transient SSH errors).
    pub(super) payload: CachedQuotaPayload,
    /// Host wall-clock Unix epoch seconds observed when `payload` was last collected.
    pub(super) collected_at_epoch_secs: i64,
    /// Monotonic local instant when `payload` was last fetched so elapsed age advances without local/remote clock skew.
    pub(super) fetched_at: Instant,
    /// Monotonic local instant of the most recent poll attempt (success or failure) enforcing the 10 s minimum cadence.
    pub(super) last_attempt_at: Instant,
    /// Whether the most recently rendered/notified state for this key was stale (`> 5m`).
    pub(super) last_notified_stale: bool,
    /// Last logged probe error string for this key so persistent SSH outages log once instead of every 10 s.
    pub(super) last_error: Option<String>,
}

impl CachedHostUsage {
    /// Returns whether `payload` is stale (`> 5m`) at `epoch_secs`.
    pub(super) const fn is_payload_stale(payload: &CachedQuotaPayload, epoch_secs: i64) -> bool {
        match payload {
            CachedQuotaPayload::Single(UsageCacheState::Available(usage)) => {
                usage.is_stale(epoch_secs)
            }
            CachedQuotaPayload::Single(UsageCacheState::Missing | UsageCacheState::Unreadable) => {
                false
            }
            CachedQuotaPayload::Antigravity(Some(snapshot)) => snapshot.is_stale(epoch_secs),
            CachedQuotaPayload::Antigravity(None) => false,
        }
    }

    /// Creates a fresh single-pool cache entry from a successful usage collection at `now`.
    pub(super) fn from_collected(
        state: UsageCacheState,
        collected_at_epoch_secs: i64,
        now: Instant,
    ) -> Self {
        let payload = CachedQuotaPayload::Single(state);
        let last_notified_stale = Self::is_payload_stale(&payload, collected_at_epoch_secs);
        Self {
            payload,
            collected_at_epoch_secs,
            fetched_at: now,
            last_attempt_at: now,
            last_notified_stale,
            last_error: None,
        }
    }

    /// Estimates the Host's current wall-clock Unix epoch seconds at `now` by advancing `collected_at_epoch_secs` monotonically.
    pub(super) fn estimated_now_epoch_secs_at(&self, now: Instant) -> i64 {
        let elapsed_secs = i64::try_from(now.saturating_duration_since(self.fetched_at).as_secs())
            .unwrap_or(i64::MAX);
        self.collected_at_epoch_secs.saturating_add(elapsed_secs)
    }

    /// Estimates the Host's current wall-clock Unix epoch seconds at `Instant::now()`.
    pub(super) fn estimated_now_epoch_secs(&self) -> i64 {
        self.estimated_now_epoch_secs_at(Instant::now())
    }

    /// Returns the remaining delay before `interval` has elapsed since `last_attempt_at`.
    pub(super) fn remaining_throttle_delay(
        &self,
        interval: Duration,
        now: Instant,
    ) -> Option<Duration> {
        interval.checked_sub(now.saturating_duration_since(self.last_attempt_at))
    }

    /// Records a successful payload poll into `cache` for `(host_id, provider)`, returning `true` when the rendered bar changed (`RULE-027`).
    pub(super) fn record_payload_success(
        cache: &mut BTreeMap<(HostId, QuotaProvider), Self>,
        key: (HostId, QuotaProvider),
        next_payload: CachedQuotaPayload,
        next_epoch_secs: i64,
        now: Instant,
    ) -> bool {
        let next_stale = Self::is_payload_stale(&next_payload, next_epoch_secs);
        let changed = match cache.get(&key) {
            None => true,
            Some(existing) => {
                existing.payload != next_payload || existing.last_notified_stale != next_stale
            }
        };
        cache.insert(
            key,
            Self {
                payload: next_payload,
                collected_at_epoch_secs: next_epoch_secs,
                fetched_at: now,
                last_attempt_at: now,
                last_notified_stale: next_stale,
                last_error: None,
            },
        );
        changed
    }

    /// Records a successful single-pool usage poll (`QuotaProvider::Claude` / `Codex`) into `cache`.
    pub(super) fn record_success(
        cache: &mut BTreeMap<(HostId, QuotaProvider), Self>,
        key: (HostId, QuotaProvider),
        next_state: UsageCacheState,
        next_epoch_secs: i64,
        now: Instant,
    ) -> bool {
        Self::record_payload_success(
            cache,
            key,
            CachedQuotaPayload::Single(next_state),
            next_epoch_secs,
            now,
        )
    }

    /// Records a successful multi-pool Antigravity quota poll into `(host_id, QuotaProvider::Antigravity)`.
    pub(super) fn record_agy_success(
        cache: &mut BTreeMap<(HostId, QuotaProvider), Self>,
        host_id: HostId,
        next_snapshot: Option<AgyQuotaSnapshot>,
        next_epoch_secs: i64,
        now: Instant,
    ) -> bool {
        Self::record_payload_success(
            cache,
            (host_id, QuotaProvider::Antigravity),
            CachedQuotaPayload::Antigravity(next_snapshot),
            next_epoch_secs,
            now,
        )
    }

    /// Records a failed usage poll into `cache` for `key` (`RULE-025`), preserving any prior snapshot,
    /// enforcing the 10 s throttle floor, and returning `(should_notify, Option<new_error_to_log>)`.
    pub(super) fn record_failure(
        cache: &mut BTreeMap<(HostId, QuotaProvider), Self>,
        key: (HostId, QuotaProvider),
        error: String,
        fallback_epoch_secs: i64,
        now: Instant,
    ) -> (bool, Option<String>) {
        match cache.get_mut(&key) {
            Some(existing) => {
                existing.last_attempt_at = now;
                let log_error = if existing.last_error.as_deref() != Some(error.as_str()) {
                    existing.last_error = Some(error.clone());
                    Some(error)
                } else {
                    None
                };
                let estimated_now = existing.estimated_now_epoch_secs_at(now);
                let now_stale = Self::is_payload_stale(&existing.payload, estimated_now);
                let changed = existing.last_notified_stale != now_stale;
                if changed {
                    existing.last_notified_stale = now_stale;
                }
                (changed, log_error)
            }
            None => {
                let empty_payload = match key.1 {
                    QuotaProvider::Antigravity => CachedQuotaPayload::Antigravity(None),
                    QuotaProvider::Claude | QuotaProvider::Codex | QuotaProvider::None => {
                        CachedQuotaPayload::Single(UsageCacheState::Missing)
                    }
                };
                cache.insert(
                    key,
                    Self {
                        payload: empty_payload,
                        collected_at_epoch_secs: fallback_epoch_secs,
                        fetched_at: now,
                        last_attempt_at: now,
                        last_notified_stale: false,
                        last_error: Some(error.clone()),
                    },
                );
                (false, Some(error))
            }
        }
    }
}

/// Resolves the active Status Bar `(UsageCacheState, now_epoch_secs, optional_pool_badge)` strictly
/// from the `(host_id, provider)` namespace without ever bleeding quota across providers.
pub(super) fn resolve_status_bar_quota(
    cache: &BTreeMap<(HostId, QuotaProvider), CachedHostUsage>,
    host_id: &HostId,
    provider: QuotaProvider,
    active_agy_model: Option<&str>,
    fallback_now_epoch_secs: i64,
) -> (UsageCacheState, i64, Option<&'static str>) {
    match provider {
        QuotaProvider::None => (UsageCacheState::Missing, fallback_now_epoch_secs, None),
        QuotaProvider::Claude | QuotaProvider::Codex => {
            match cache.get(&(host_id.clone(), provider)) {
                Some(cached) => match &cached.payload {
                    CachedQuotaPayload::Single(state) => {
                        (state.clone(), cached.estimated_now_epoch_secs(), None)
                    }
                    CachedQuotaPayload::Antigravity(_) => (
                        UsageCacheState::Missing,
                        cached.estimated_now_epoch_secs(),
                        None,
                    ),
                },
                None => (UsageCacheState::Missing, fallback_now_epoch_secs, None),
            }
        }
        QuotaProvider::Antigravity => {
            match cache.get(&(host_id.clone(), QuotaProvider::Antigravity)) {
                Some(cached) => match &cached.payload {
                    CachedQuotaPayload::Antigravity(Some(snapshot)) => {
                        match select_agy_quota_pool_for_model(snapshot, active_agy_model) {
                            Some(pool) => {
                                let badge = (snapshot.pools.len() > 1 && !pool.badge().is_empty())
                                    .then_some(pool.badge());
                                (
                                    UsageCacheState::Available(pool.usage.clone()),
                                    cached.estimated_now_epoch_secs(),
                                    badge,
                                )
                            }
                            None => (
                                UsageCacheState::Missing,
                                cached.estimated_now_epoch_secs(),
                                None,
                            ),
                        }
                    }
                    CachedQuotaPayload::Antigravity(None) | CachedQuotaPayload::Single(_) => (
                        UsageCacheState::Missing,
                        cached.estimated_now_epoch_secs(),
                        None,
                    ),
                },
                None => (UsageCacheState::Missing, fallback_now_epoch_secs, None),
            }
        }
    }
}

/// Cache key isolating Daily Audit probe state per `(HostId, repository key)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct DailyAuditCacheKey {
    /// Host owning the `$OWO_HOME/audits/` directory.
    pub(super) host_id: HostId,
    /// Stable identifier for the active Tickets GitHub repo (`gh:owner/repo`).
    pub(super) repo_key: String,
}

/// Cached Daily Audit probe result paired with its monotonic fetch timestamp for refresh throttling.
#[derive(Debug, Clone)]
pub(super) struct CachedDailyAuditStatus {
    /// Latest successful probe result (`None` when active directory is not a git repo).
    pub(super) result: Option<DailyAuditProbeResult>,
    /// Monotonic millisecond timestamp when this entry was last probed.
    pub(super) fetched_at_ms: u64,
}

/// One-click "Enable OwO status line" Micro-Approval (`#371`); `dir == None` keeps it inert (sim, no `$HOME`).
#[derive(Default)]
pub(super) struct StatusLineOffer {
    /// `~/Library/Application Support/owo-mux`, home of the "don't ask again" marker.
    pub(super) dir: Option<PathBuf>,
    /// Checked once per app run, on the first local Claude Code or agy Session.
    pub(super) checked: bool,
    pub(super) toast: Option<ToastId>,
    /// `(user settings file, owo-statusline launcher)` the click writes.
    pub(super) target: Option<(PathBuf, PathBuf)>,
}

/// Marker written when the user dismisses the status line toast with `×` ("don't ask again").
pub(super) const STATUS_LINE_DECLINED_MARKER: &str = "status-line-offer-declined";

/// Dedupe key for the single status line Micro-Approval toast.
pub(super) const STATUS_LINE_OFFER_DEDUPE_KEY: &str = "status-line-offer";

/// Prepends the shared harness statusline `--settings` for a local launch of a hooked agent (`claude`, `agy`)
/// unless its user or project settings already declare a `statusLine` (`AgentRegistry::apply_status_line_settings`).
/// Resolves the working directory like the PTY: `~` or none means HOME.
pub(super) fn apply_local_harness_status_line(
    agents: &AgentRegistry,
    agent_id_or_cmd: &str,
    args: Vec<String>,
    working_directory: Option<&str>,
) -> Vec<String> {
    let Some(home) = std::env::var_os("HOME")
        .filter(|raw| !raw.is_empty())
        .map(PathBuf::from)
    else {
        return args;
    };
    let cwd = match working_directory {
        Some("~") | None => home.clone(),
        Some(dir) => dir
            .strip_prefix("~/")
            .map_or_else(|| PathBuf::from(dir), |rest| home.join(rest)),
    };
    apply_harness_status_line(agents, agent_id_or_cmd, args, &home, Some(&cwd))
}

pub(super) fn sync_last_error_toast_into<B: owo_mux_core::BellPlayer>(
    last_error: &Option<String>,
    last_toasted_error: &mut Option<String>,
    toasts: &mut ToastCenter,
    notifications: &owo_mux_core::NotificationSettings,
    now_ms: u64,
    bell: &mut B,
) -> bool {
    if last_error == last_toasted_error {
        return false;
    }
    *last_toasted_error = last_error.clone();
    let Some(message) = last_error.clone() else {
        return false;
    };
    let mut request = ToastRequest::new(ToastKind::Error, "Error")
        .with_body(message.clone())
        .with_dedupe_key(format!("error:{message}"));
    if error_should_offer_configure_hosts(&message) {
        request = request.with_action(ToastActionButton::configure_settings());
    }
    toasts.push(request, notifications, now_ms, bell).shown
}

/// Computes bottom-right toast clearance above Row 3 whenever either Col 2's status bar or Col 3's right-drawer footer occupies the bottom-right band.
pub(super) const fn resolve_toast_bottom_inset_px(
    status_bar_visible: bool,
    right_drawer_open: bool,
) -> f32 {
    if status_bar_visible || right_drawer_open {
        STATUS_BAR_HEIGHT_PX
    } else {
        0.0
    }
}

/// Returns the next 20 Hz status-bar breathing deadline strictly while the Daily Audit button is visible (`0 Hz` otherwise, `RULE-024`).
pub(super) const fn status_bar_breathing_next_deadline_ms(
    now_ms: u64,
    audit_pill_visible: bool,
) -> Option<u64> {
    if audit_pill_visible {
        Some(now_ms.saturating_add(crate::theme::BREATHING_FRAME_INTERVAL_MS))
    } else {
        None
    }
}

/// Resolves `(host_id, repo_slug, active_cwd, cache_key)` for the active Session's Daily Audit probe,
/// gated strictly on a detected, configured Tickets workspace repository (`RULE-024`).
pub(super) fn resolve_daily_audit_target(
    is_external_app: bool,
    host_id: &HostId,
    working_directory: Option<&str>,
    current_repo: Option<&RepoSlug>,
    has_tickets_config_error: bool,
) -> Option<(HostId, RepoSlug, Option<String>, DailyAuditCacheKey)> {
    if is_external_app || has_tickets_config_error {
        return None;
    }
    let repo = current_repo?.clone();
    let active_cwd = working_directory
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map(ToString::to_string);
    let key = DailyAuditCacheKey {
        host_id: host_id.clone(),
        repo_key: format!("gh:{}", repo.full_name()),
    };
    Some((host_id.clone(), repo, active_cwd, key))
}

/// Returns `true` when cached Daily Audit state should be re-probed (absent, older than 10 min, or local date rolled over).
pub(super) fn should_refresh_daily_audit_cache(
    cached: Option<&CachedDailyAuditStatus>,
    now_ms: u64,
    today_ymd: (i32, u32, u32),
) -> bool {
    let Some(entry) = cached else {
        return true;
    };
    if now_ms.saturating_sub(entry.fetched_at_ms) >= DAILY_AUDIT_REFRESH_INTERVAL_MS {
        return true;
    }
    entry
        .result
        .as_ref()
        .is_some_and(|probe| probe.evaluated_today_ymd != today_ymd)
}

/// Planned action when the user clicks the Bottom Status Bar Daily Audit button (`RULE-024`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DailyAuditNudgePlan {
    /// Active session is an external app (not an interactive terminal agent).
    RejectExternalApp,
    /// Active session is a plain interactive shell (never inject natural-language commands into a shell).
    RejectPlainShell,
    /// Active session has stopped and cannot accept terminal input.
    RejectStopped,
    /// Active coding-agent session is currently mid-turn: paste without `\r` so we never interrupt it.
    PasteOnlyBusy,
    /// Active coding-agent session is idle/waiting: bracketed paste followed by delayed `\r`.
    PasteAndSubmit,
}

/// Classifies the safe click action for the active Session before injecting a Daily Audit nudge.
pub(super) const fn plan_daily_audit_nudge_action(
    is_external_app: bool,
    detected_agent: DetectedAgentKind,
    status: SessionStatus,
) -> DailyAuditNudgePlan {
    if is_external_app {
        return DailyAuditNudgePlan::RejectExternalApp;
    }
    if matches!(status, SessionStatus::Stopped) {
        return DailyAuditNudgePlan::RejectStopped;
    }
    if matches!(detected_agent, DetectedAgentKind::Shell) {
        return DailyAuditNudgePlan::RejectPlainShell;
    }
    if matches!(status, SessionStatus::Running) {
        return DailyAuditNudgePlan::PasteOnlyBusy;
    }
    DailyAuditNudgePlan::PasteAndSubmit
}

/// Planned sync action for `sync_status_bar_usage_poll_task`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusBarPollSyncPlan {
    /// Existing poller already targets `(host, provider, session)` and no forced or initial probe is due.
    SkipUnchanged,
    /// Spawn or retarget the poller immediately with zero initial throttle delay.
    StartImmediate,
    /// Spawn or retarget the poller after waiting out the remaining throttle delay.
    StartAfterDelay(Duration),
}

/// Computes whether `sync_status_bar_usage_poll_task` should skip, probe immediately, or honor throttle delay.
pub(super) fn plan_status_bar_poll_sync(
    force_immediate: bool,
    task_running: bool,
    target_matches: bool,
    needs_initial_data: bool,
    remaining_throttle: Option<Duration>,
) -> StatusBarPollSyncPlan {
    if !force_immediate && task_running && target_matches && !needs_initial_data {
        return StatusBarPollSyncPlan::SkipUnchanged;
    }
    if force_immediate || needs_initial_data {
        return StatusBarPollSyncPlan::StartImmediate;
    }
    match remaining_throttle {
        Some(delay) if !delay.is_zero() => StatusBarPollSyncPlan::StartAfterDelay(delay),
        _ => StatusBarPollSyncPlan::StartImmediate,
    }
}

/// Returns the panel dirty mask for `Cmd+R` (`refresh_all_and_redraw_terminal`), always dirtying `PanelDirtyMask::STATUS_BAR`.
pub(super) fn refresh_all_panel_dirty_mask(tracking_changed: bool) -> PanelDirtyMask {
    route_panel_dirty_mask(FrameDirtyInputs {
        chrome_dirty: tracking_changed,
        status_bar_changed: true,
        ..Default::default()
    })
}

/// Active host and session whose Bottom Status Bar staleness caches should be invalidated on reload.
pub(super) struct StatusBarReloadTarget<'a> {
    pub(super) active_host_id: &'a HostId,
    pub(super) active_session_id: Option<SessionId>,
    pub(super) expire_host_usage_throttle: bool,
}

/// Mutable Bottom Status Bar caches invalidated on explicit reload (`Cmd+R`) or session switch.
pub(super) struct StatusBarReloadCaches<'a> {
    pub(super) usage_by_host: &'a mut BTreeMap<(HostId, QuotaProvider), CachedHostUsage>,
    pub(super) agent_context_polled_at: &'a mut HashMap<SessionId, Instant>,
    pub(super) claude_hook_seen_by_session: &'a mut HashMap<SessionId, ClaudeHookSeenState>,
    pub(super) last_claude_hook_poll_ms: &'a mut u64,
}

/// Clears throttle and staleness state for `target` without discarding rendered quota or Daily Audit snapshots during in-flight probes.
pub(super) fn invalidate_status_bar_reload_caches(
    target: StatusBarReloadTarget<'_>,
    caches: StatusBarReloadCaches<'_>,
    now: Instant,
    interval: Duration,
) {
    if target.expire_host_usage_throttle {
        let expired_attempt_at = now
            .checked_sub(interval.saturating_add(Duration::from_millis(1)))
            .or_else(|| now.checked_sub(interval));
        for ((host_id, _), cached) in caches.usage_by_host.iter_mut() {
            if host_id == target.active_host_id
                && let Some(expired) = expired_attempt_at
            {
                cached.last_attempt_at = expired;
            }
        }
    }
    if let Some(session_id) = target.active_session_id {
        caches.agent_context_polled_at.remove(&session_id);
        if let Some((_, _, _, mtime)) = caches.claude_hook_seen_by_session.get_mut(&session_id) {
            *mtime = None;
        }
    }
    *caches.last_claude_hook_poll_ms = 0;
}

/// Returns `true` when `sync_status_bar_usage_poll_task` must run on a `chrome_dirty` tick:
/// either polling eligibility flipped, no task is running yet, or `(host, provider, session)` changed.
pub(super) fn status_bar_poll_target_changed(
    needs_polling: bool,
    task_running: bool,
    current: (Option<&HostId>, Option<QuotaProvider>, Option<SessionId>),
    next: Option<(&HostId, QuotaProvider, Option<SessionId>)>,
) -> bool {
    if !needs_polling {
        return task_running;
    }
    if !task_running {
        return true;
    }
    let Some((next_host, next_provider, next_session)) = next else {
        return true;
    };
    current.0 != Some(next_host) || current.1 != Some(next_provider) || current.2 != next_session
}

/// Returns `true` when the Bottom Status Bar should poll plan quota for `(is_local_host, provider)`.
/// Local Claude polls when either a usage cache file (`usage.toml`/`usage.txt`) exists or an active
/// structured/hook target is present (so `statusLine` hook `rate_limits` still populate `5h`/`7d`).
pub(super) const fn should_poll_plan_usage_for_provider(
    usage_pill_enabled: bool,
    needs_usage_cache: bool,
    is_local_host: bool,
    provider: QuotaProvider,
    local_cache_present: bool,
    has_active_structured_target: bool,
) -> bool {
    if !usage_pill_enabled || !needs_usage_cache {
        return false;
    }
    match provider {
        QuotaProvider::Claude => {
            if is_local_host {
                local_cache_present || has_active_structured_target
            } else {
                true
            }
        }
        QuotaProvider::Antigravity | QuotaProvider::Codex => true,
        QuotaProvider::None => false,
    }
}

/// Selects up to `max_per_tick` unfocused local agent Sessions whose structured context has never
/// been probed or is older than `refresh_interval`, ordered unpolled/oldest-first (`RULE-024`).
pub(super) fn select_due_unfocused_local_agent_targets(
    candidates: Vec<(SessionId, AgentProbeTarget)>,
    last_polled_at: &HashMap<SessionId, Instant>,
    now: Instant,
    refresh_interval: Duration,
    max_per_tick: usize,
) -> Vec<(SessionId, AgentProbeTarget)> {
    if max_per_tick == 0 {
        return Vec::new();
    }
    let mut due: Vec<(Option<Instant>, SessionId, AgentProbeTarget)> = candidates
        .into_iter()
        .filter_map(|(session_id, probe)| {
            let last_polled = last_polled_at.get(&session_id).copied();
            let is_due = last_polled.is_none_or(|polled_at| {
                now.saturating_duration_since(polled_at) >= refresh_interval
            });
            is_due.then_some((last_polled, session_id, probe))
        })
        .collect();
    due.sort_by_key(|(last_polled, session_id, _)| (*last_polled, *session_id));
    due.truncate(max_per_tick);
    due.into_iter()
        .map(|(_, session_id, probe)| (session_id, probe))
        .collect()
}

/// Result of probing one local agent Session's structured context store on a background worker.
pub(super) type PolledLocalAgentContext = (
    SessionId,
    DetectedAgentKind,
    String,
    Option<AgentContextSnapshot>,
);

/// Probes structured context snapshots for a batch of local agent Sessions on a background worker.
pub(super) fn probe_local_agent_contexts(
    targets: Vec<(SessionId, AgentProbeTarget)>,
    now_epoch: i64,
) -> Vec<PolledLocalAgentContext> {
    targets
        .into_iter()
        .map(|(session_id, probe)| {
            let (ctx, _) = read_local_agent_context_and_codex_quota(&probe, now_epoch);
            (session_id, probe.agent, probe.cwd, ctx)
        })
        .collect()
}

/// Per-Session highest applied Claude hook `(seq, lifecycle_seq, context_reset_seq, file_mtime)` (`#484`, `#498`).
pub(super) type ClaudeHookSeenState = (u64, u64, u64, Option<std::time::SystemTime>);

/// Polls per-session structured Claude Code hook/statusLine files (`session-<id>.json`) under
/// `home_path` and applies newly written Layer-1 state, `active_subagents`, and context only to
/// local Claude/Shell sessions. Clears existing Layer 1/2/3 context and status-bar context cache
/// only when `context_reset_seq` advances (`#484`, `#498`).
pub(super) fn poll_local_claude_hook_telemetry_from_home<S: SessionBackend, T: TerminalBackend>(
    home_path: &Path,
    runtime: &mut CockpitRuntime<S, T>,
    claude_hook_seen_by_session: &mut HashMap<SessionId, ClaudeHookSeenState>,
    status_bar_agent_context_by_session: &mut HashMap<SessionId, AgentContextSnapshot>,
    now_ms: u64,
) -> bool {
    let local_host_id = runtime.local_host_id().clone();
    let local_session_ids: Vec<SessionId> = runtime
        .controller()
        .sessions()
        .iter()
        .filter(|s| {
            s.host_id == local_host_id
                && matches!(
                    s.detected_agent,
                    DetectedAgentKind::ClaudeCode | DetectedAgentKind::Shell
                )
        })
        .map(|s| s.id)
        .collect();
    let mut changed = false;
    for session_id in local_session_ids {
        let path = claude_telemetry_session_path(home_path, session_id.raw());
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let mtime = meta.modified().ok();
        let (prev_seq, prev_lifecycle_seq, prev_context_reset_seq, prev_mtime) =
            claude_hook_seen_by_session
                .get(&session_id)
                .copied()
                .unwrap_or((0, 0, 0, None));
        if mtime.is_some() && mtime == prev_mtime {
            continue;
        }
        let Some(state) = load_claude_hook_telemetry_from_home(home_path, session_id.raw()) else {
            continue;
        };
        if state.seq == 0 || state.seq <= prev_seq {
            claude_hook_seen_by_session.insert(
                session_id,
                (prev_seq, prev_lifecycle_seq, prev_context_reset_seq, mtime),
            );
            continue;
        }
        let lifecycle_advanced = state.lifecycle_seq > prev_lifecycle_seq;
        let clear_context = state.context_reset_seq > prev_context_reset_seq;
        claude_hook_seen_by_session.insert(
            session_id,
            (
                state.seq,
                state.lifecycle_seq.max(prev_lifecycle_seq),
                state.context_reset_seq.max(prev_context_reset_seq),
                mtime,
            ),
        );
        let telemetry = state.to_session_telemetry();
        let program_state = lifecycle_advanced
            .then(|| state.lifecycle_program_status_state())
            .flatten();
        match runtime.apply_layer1_agent_telemetry(
            session_id,
            program_state,
            Some(telemetry),
            clear_context,
            now_ms,
        ) {
            Ok(updated) => changed |= updated,
            Err(err) => {
                eprintln!("owo-mux failed to apply Claude hook telemetry for {session_id}: {err}")
            }
        }
        if state.claude_session_id.is_some() || clear_context {
            match runtime.set_session_agent_session_id(session_id, state.claude_session_id.clone())
            {
                Ok(updated) => changed |= updated,
                Err(err) => {
                    eprintln!("owo-mux failed to apply Claude session ID for {session_id}: {err}");
                }
            }
        }
        match state.context {
            Some(ctx) => {
                let prev_ctx = status_bar_agent_context_by_session.get(&session_id);
                if prev_ctx != Some(&ctx) {
                    status_bar_agent_context_by_session.insert(session_id, ctx);
                    changed = true;
                }
            }
            None if clear_context
                && status_bar_agent_context_by_session
                    .remove(&session_id)
                    .is_some() =>
            {
                changed = true;
            }
            None => {}
        }
    }
    changed
}

/// Inputs for projecting a context-aware Row 3 Col 2 `StatusBarView` on non-terminal surfaces.
pub(super) struct NonTerminalStatusBarInput<'a> {
    /// Active Center Stage view variant.
    pub(super) center_view: &'a owo_mux_core::CenterStageView,
    /// Optional live navigated URL reported by the active embedded browser.
    pub(super) active_browser_url: Option<&'a str>,
    /// Number of configured workspace folders in the sidebar.
    pub(super) workspace_count: usize,
    /// Number of open sessions in the cockpit.
    pub(super) session_count: usize,
    /// Active theme preset display label (for example `"OwO Brass"`).
    pub(super) theme_label: &'a str,
    /// Optional display label of the active Host.
    pub(super) active_host_label: Option<&'a str>,
    /// Optional full `owner/repo` slug tracked by Tickets/Kanban.
    pub(super) tickets_repo: Option<&'a str>,
    /// Whether Tickets/Kanban currently has a config or sync error.
    pub(super) tickets_has_error: bool,
    /// Display label of the active Ambient preset.
    pub(super) ambient_preset_label: &'a str,
}

/// Projects a context-aware Row 3 Col 2 `StatusBarView` when a non-terminal Center Stage surface
/// (Manage, Kanban, System Monitor, Ambient, `owo-ui://` Browser, or local HTML Artifact) is active (`RULE-024`).
///
/// Returns `None` for `CenterStageView::Terminal` so normal terminal telemetry projection runs.
pub(super) fn project_non_terminal_status_bar(
    input: &NonTerminalStatusBarInput<'_>,
) -> Option<owo_mux_core::StatusBarView> {
    let NonTerminalStatusBarInput {
        center_view,
        active_browser_url,
        workspace_count,
        session_count,
        theme_label,
        active_host_label,
        tickets_repo,
        tickets_has_error,
        ambient_preset_label,
    } = *input;
    let (route, health_label, tooltip, tone) = match center_view {
        owo_mux_core::CenterStageView::Terminal => return None,
        owo_mux_core::CenterStageView::BuiltInWebViewSession { surface, .. } => match surface {
            owo_mux_core::MuxBuiltInSurface::SessionTracker => {
                let route = if workspace_count > 0 {
                    let noun = if workspace_count == 1 {
                        "workspace"
                    } else {
                        "workspaces"
                    };
                    format!("owo-mux://manage \u{00b7} {workspace_count} {noun}")
                } else if session_count > 0 {
                    let noun = if session_count == 1 {
                        "session"
                    } else {
                        "sessions"
                    };
                    format!("owo-mux://manage \u{00b7} {session_count} {noun}")
                } else {
                    "owo-mux://manage".to_string()
                };
                (
                    route,
                    "config synced \u{00b7} built-in".to_string(),
                    "Manage workspaces & sessions · built-in surface".to_string(),
                    owo_mux_core::StatusBarTone::Green,
                )
            }
            owo_mux_core::MuxBuiltInSurface::Kanban => {
                let route = match tickets_repo.map(str::trim).filter(|r| !r.is_empty()) {
                    Some(repo) => format!("owo-mux://kanban \u{00b7} {repo}"),
                    None => "owo-mux://kanban".to_string(),
                };
                let (health, tone) = if tickets_has_error {
                    (
                        "sync error \u{00b7} built-in".to_string(),
                        owo_mux_core::StatusBarTone::Red,
                    )
                } else {
                    (
                        "live \u{00b7} built-in".to_string(),
                        owo_mux_core::StatusBarTone::Green,
                    )
                };
                (
                    route,
                    health,
                    "Kanban board · built-in surface".to_string(),
                    tone,
                )
            }
            owo_mux_core::MuxBuiltInSurface::SystemMonitor => {
                let health = match active_host_label.map(str::trim).filter(|h| !h.is_empty()) {
                    Some(host) => format!("live \u{00b7} {host}"),
                    None => "live \u{00b7} built-in".to_string(),
                };
                (
                    "owo-mux://system-monitor".to_string(),
                    health,
                    "System Monitor · built-in surface".to_string(),
                    owo_mux_core::StatusBarTone::Green,
                )
            }
            owo_mux_core::MuxBuiltInSurface::Ambient => (
                "owo-mux://ambient".to_string(),
                format!("{ambient_preset_label} \u{00b7} built-in"),
                "Ambient settings · built-in surface".to_string(),
                owo_mux_core::StatusBarTone::Green,
            ),
        },
        owo_mux_core::CenterStageView::WebViewSession { target, .. } => {
            let raw_route = active_browser_url
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| target.uri());
            let route = raw_route
                .chars()
                .filter(|ch| !ch.is_control())
                .collect::<String>()
                .trim()
                .trim_end_matches('/')
                .to_string();
            let is_web_origin = route.starts_with("http://") || route.starts_with("https://");
            let health = if is_web_origin {
                "browser.* ready \u{00b7} Embedded".to_string()
            } else {
                format!("{theme_label} \u{00b7} Embedded")
            };
            let tooltip = format!("{} · {}", target.title(), health);
            (route, health, tooltip, owo_mux_core::StatusBarTone::Green)
        }
        owo_mux_core::CenterStageView::Artifact { path, title } => {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| title.trim());
            let route = if name.is_empty() {
                "owo-artifact://local".to_string()
            } else {
                format!("owo-artifact://{name}")
            };
            (
                route,
                "local artifact \u{00b7} read-only".to_string(),
                format!("Local HTML artifact · {}", path.display()),
                owo_mux_core::StatusBarTone::Dim,
            )
        }
    };

    Some(owo_mux_core::StatusBarView {
        segments: Vec::new(),
        folder_name: Some(route),
        audit_pill: None,
        system_pill: Some(owo_mux_core::StatusBarSystemPill {
            host_label: None,
            label: health_label,
            metrics: Vec::new(),
            tooltip,
            tone,
        }),
    })
}

impl CockpitShell {
    /// Polls per-session structured Claude Code hook/statusLine files (`session-<id>.json`) at most
    /// once every 250 ms (mtime-gated) and applies newly written Layer-1 state, `active_subagents`,
    /// and context only to local Claude/Shell sessions (`#484`).
    pub(super) fn poll_local_claude_hook_telemetry(&mut self, now_ms: u64) -> bool {
        const CLAUDE_HOOK_POLL_INTERVAL_MS: u64 = 250;
        if self.sim_mode
            || now_ms.saturating_sub(self.last_claude_hook_poll_ms) < CLAUDE_HOOK_POLL_INTERVAL_MS
        {
            return false;
        }
        self.last_claude_hook_poll_ms = now_ms;
        let Some(home) = std::env::var_os("HOME").filter(|raw| !raw.is_empty()) else {
            return false;
        };
        poll_local_claude_hook_telemetry_from_home(
            Path::new(&home),
            &mut self.runtime,
            &mut self.claude_hook_seen_by_session,
            &mut self.status_bar_agent_context_by_session,
            now_ms,
        )
    }

    /// Shows the "Enable OwO status line" Micro-Approval once per run when a local Claude Code or agy Session
    /// appears, the user's settings declare no `statusLine`, a harness script exists, and it wasn't declined.
    pub(super) fn offer_status_line(&mut self, cx: &mut Context<Self>) {
        if self.status_line_offer.checked || self.status_line_offer.dir.is_none() {
            return;
        }
        let local = self.runtime.local_host_id().clone();
        let Some(agent) = self
            .runtime
            .controller()
            .sessions()
            .iter()
            .filter(|session| session.host_id == local)
            .find_map(|session| match session.detected_agent {
                DetectedAgentKind::ClaudeCode => Some("claude"),
                DetectedAgentKind::GeminiAntigravity => Some("agy"),
                _ => None,
            })
        else {
            return;
        };
        self.status_line_offer.checked = true;
        let Some(dir) = self.status_line_offer.dir.as_deref() else {
            return;
        };
        let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
            return;
        };
        let home = PathBuf::from(home);
        let owo_home = std::env::var("OWO_HOME").ok();
        let launcher = status_line_launcher(&home);
        // shortcut: a custom CLAUDE_CONFIG_DIR is never offered; read it if users with one ask for the toast.
        if dir.join(STATUS_LINE_DECLINED_MARKER).exists()
            || std::env::var_os("CLAUDE_CONFIG_DIR").is_some()
            || !launcher.is_file()
            || resolve_harness_status_line_script(&home, owo_home.as_deref()).is_none()
        {
            return;
        }
        let Some(target) =
            self.tickets
                .config
                .agents
                .status_line_enable_target(agent, &home, |path: &Path| {
                    std::fs::read_to_string(path)
                })
        else {
            return;
        };
        let request = ToastRequest::new(ToastKind::NeedsAttention, "Enable OwO status line")
            .with_body(format!(
                "Adds only a `statusLine` entry to {} so typed agents show ctx % and 5h/7d usage. Dismiss with × to stop asking.",
                target.display()
            ))
            .with_action(ToastActionButton::new(
                "Enable",
                ToastAction::EnableStatusLine,
            ))
            .with_dedupe_key(STATUS_LINE_OFFER_DEDUPE_KEY);
        let outcome = self.push_toast(request, cx);
        if outcome.shown {
            self.status_line_offer.toast = outcome.toast_id;
            self.status_line_offer.target = Some((target, launcher));
        }
    }

    /// Writes the `statusLine` key the user just approved; failures surface as an Error toast.
    pub(super) fn enable_status_line(&mut self, cx: &mut Context<Self>) {
        self.status_line_offer.toast = None;
        let Some((target, launcher)) = self.status_line_offer.target.take() else {
            return;
        };
        if let Err(err) = enable_status_line_in_settings_file(&target, &launcher) {
            let request =
                ToastRequest::new(ToastKind::Error, "Couldn't enable the OwO status line")
                    .with_body(err.to_string());
            if !self.push_toast(request, cx).shown {
                eprintln!("owo-mux status line enable failed: {err}");
            }
        }
    }

    /// Returns `true` when `agent` has a structured local/remote store reader (`agy`, `codex`, `claude`, `gemini`, `grok`).
    pub(super) const fn supports_structured_context_probe(agent: DetectedAgentKind) -> bool {
        matches!(
            agent,
            DetectedAgentKind::GeminiAntigravity
                | DetectedAgentKind::Codex
                | DetectedAgentKind::ClaudeCode
                | DetectedAgentKind::GeminiCli
                | DetectedAgentKind::Grok
        )
    }

    /// Builds `(session_id, AgentProbeTarget)` for `session_id` when it runs a structured-store agent with a non-empty working directory.
    pub(super) fn agent_probe_target_for_session(
        &self,
        session_id: SessionId,
    ) -> Option<(SessionId, AgentProbeTarget)> {
        let session = self.runtime.controller().session(session_id)?;
        if !Self::supports_structured_context_probe(session.detected_agent) {
            return None;
        }
        let cwd = session
            .working_directory
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())?;
        let backend = self.runtime.session_backend();
        let pane_pid = backend
            .session_pane_info(session_id)
            .and_then(|(discovered, _)| discovered.pane.pane_pid);
        let tmux_pane_id = backend.session_tmux_pane_id(session_id);
        Some((
            session.id,
            AgentProbeTarget {
                agent: session.detected_agent,
                cwd: cwd.to_string(),
                owo_session_id: Some(session.id.raw()),
                pane_pid,
                tmux_pane_id,
            },
        ))
    }

    /// Applies a polled structured agent context reading to `session_id` if it still matches `(polled_agent, polled_cwd)`.
    ///
    /// Returns `(status_bar_context_changed, sidebar_telemetry_changed)`.
    pub(super) fn apply_polled_agent_context(
        &mut self,
        session_id: SessionId,
        polled_agent: DetectedAgentKind,
        polled_cwd: &str,
        next_context: Option<AgentContextSnapshot>,
        polled_at: Instant,
    ) -> (bool, bool) {
        let still_matching = self
            .runtime
            .controller()
            .session(session_id)
            .is_some_and(|session| {
                session.detected_agent == polled_agent
                    && session.working_directory.as_deref().map(str::trim) == Some(polled_cwd)
            });
        if !still_matching {
            return (false, false);
        }
        self.status_bar_agent_context_polled_at
            .insert(session_id, polled_at);
        let mut context_changed = false;
        let prev_ctx = self.status_bar_agent_context_by_session.get(&session_id);
        if prev_ctx != next_context.as_ref() {
            context_changed = true;
            match &next_context {
                Some(ctx) => {
                    self.status_bar_agent_context_by_session
                        .insert(session_id, ctx.clone());
                }
                None => {
                    self.status_bar_agent_context_by_session.remove(&session_id);
                }
            }
        }
        let fallback_pct = next_context
            .as_ref()
            .and_then(AgentContextSnapshot::context_percent);
        let polled_agent_session_id = next_context
            .as_ref()
            .and_then(|ctx| ctx.agent_session_id.clone());
        let now_ms = self.elapsed_ms();
        let mut telemetry_changed = match self.runtime.set_session_fallback_context_percent(
            session_id,
            fallback_pct,
            now_ms,
        ) {
            Ok(changed) => changed,
            Err(err) => {
                eprintln!(
                    "owo-mux failed to apply structured fallback context for {session_id}: {err}"
                );
                false
            }
        };
        if let Some(agent_sid) = polled_agent_session_id {
            match self
                .runtime
                .set_session_agent_session_id(session_id, Some(agent_sid))
            {
                Ok(changed) => telemetry_changed |= changed,
                Err(err) => {
                    eprintln!("owo-mux failed to apply agent session ID for {session_id}: {err}");
                }
            }
        }
        (context_changed, telemetry_changed)
    }

    /// Spawns an immediate one-shot `Utility`-QoS full refresh of active Host system metrics (CPU/RAM/Disk),
    /// agent plan usage (`5h`/`7d`/`pace`), and structured context (`agy`, `codex`, `claude`, `gemini`) for active and local unfocused Sessions.
    pub(super) fn trigger_full_refresh_background_probes(&mut self, cx: &mut Context<Self>) {
        self.manual_refresh_generation = self.manual_refresh_generation.wrapping_add(1);
        let generation = self.manual_refresh_generation;
        self.maybe_refresh_active_daily_audit(true, cx);

        let active_host_id = self.active_status_bar_host_id();
        if self.is_system_monitor_actively_visible()
            && self
                .system_monitor
                .as_ref()
                .is_some_and(|monitor| monitor.selected_host_id() != &active_host_id)
        {
            self.restart_system_monitor_poll_task(cx);
        }

        let Some(target) = self.build_metrics_host_target(&active_host_id) else {
            self.manual_refresh_task = None;
            self.sync_status_bar_usage_poll_task(cx);
            return;
        };

        let prev_cpu_ticks = self
            .system_monitor
            .as_ref()
            .and_then(|monitor| monitor.last_cpu_ticks(&active_host_id))
            .or_else(|| {
                self.last_system_metrics_by_host
                    .get(&active_host_id)
                    .and_then(|snap| snap.raw_cpu_ticks.clone())
            });

        let active_session_id = self.runtime.controller().active_session_id();
        let active_agent_target =
            active_session_id.and_then(|id| self.agent_probe_target_for_session(id));
        let extra_local_targets = self.unfocused_local_structured_context_targets();

        let usage_override = self.bridges_config.usage_tsv_path.clone();
        let collect_usage = self.bridges_config.usage_pill_enabled;
        let active_provider = self.active_status_bar_quota_provider();

        self.manual_refresh_task = Some(cx.spawn(async move |this, cx| {
            let active_probe_clone = active_agent_target.as_ref().map(|(_, probe)| probe.clone());
            let result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let refreshed = collect_full_refresh_metrics_for_host(
                    &target,
                    prev_cpu_ticks.as_ref(),
                    collect_usage,
                    active_probe_clone.as_ref(),
                    usage_override.as_deref(),
                )?;
                let now_epoch = current_epoch_secs();
                let extra_contexts = probe_local_agent_contexts(extra_local_targets, now_epoch);
                Ok::<_, CoreError>((refreshed, extra_contexts))
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.manual_refresh_generation != generation {
                    return;
                }
                shell.manual_refresh_task = None;
                let host_still_registered = shell
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .any(|host| host.id == active_host_id);
                if !host_still_registered {
                    return;
                }
                let poll_now = Instant::now();
                shell
                    .status_bar_agent_context_by_session
                    .retain(|session_id, _| {
                        shell.runtime.controller().session(*session_id).is_some()
                    });
                shell
                    .status_bar_agent_context_polled_at
                    .retain(|session_id, _| {
                        shell.runtime.controller().session(*session_id).is_some()
                    });
                match result {
                    Ok((
                        FullRefreshMetricsResult {
                            snapshot,
                            claude_usage,
                            agy_quota,
                            codex_usage,
                            agent_context: active_agent_context,
                        },
                        extra_contexts,
                    )) => {
                        let collected_at_epoch_secs = snapshot.collected_at_epoch_secs;
                        shell
                            .last_system_metrics_by_host
                            .insert(active_host_id.clone(), snapshot.clone());
                        let mut monitor_updated = false;
                        if let Some(monitor) = shell.system_monitor.as_mut()
                            && monitor.selected_host_id() == &active_host_id
                        {
                            monitor.apply_snapshot(snapshot);
                            monitor_updated = true;
                        }
                        if shell.bridges_config.usage_pill_enabled {
                            if let Some(claude_state) = claude_usage {
                                CachedHostUsage::record_success(
                                    &mut shell.status_bar_usage_by_host,
                                    (active_host_id.clone(), QuotaProvider::Claude),
                                    claude_state,
                                    collected_at_epoch_secs,
                                    poll_now,
                                );
                            }
                            CachedHostUsage::record_agy_success(
                                &mut shell.status_bar_usage_by_host,
                                active_host_id.clone(),
                                agy_quota,
                                collected_at_epoch_secs,
                                poll_now,
                            );
                            if let Some(codex_state) = codex_usage {
                                CachedHostUsage::record_success(
                                    &mut shell.status_bar_usage_by_host,
                                    (active_host_id.clone(), QuotaProvider::Codex),
                                    codex_state,
                                    collected_at_epoch_secs,
                                    poll_now,
                                );
                            }
                        }
                        let mut telemetry_changed = false;
                        if let Some((session_id, probe)) = active_agent_target {
                            let (_, tel_changed) = shell.apply_polled_agent_context(
                                session_id,
                                probe.agent,
                                &probe.cwd,
                                active_agent_context,
                                poll_now,
                            );
                            telemetry_changed |= tel_changed;
                        }
                        for (session_id, polled_agent, polled_cwd, next_ctx) in extra_contexts {
                            let (_, tel_changed) = shell.apply_polled_agent_context(
                                session_id,
                                polled_agent,
                                &polled_cwd,
                                next_ctx,
                                poll_now,
                            );
                            telemetry_changed |= tel_changed;
                        }
                        shell.sync_status_bar_usage_poll_task(cx);
                        shell.notify_panels(
                            route_panel_dirty_mask(FrameDirtyInputs {
                                chrome_dirty: telemetry_changed,
                                status_bar_changed: true,
                                ..Default::default()
                            }),
                            cx,
                        );
                        if monitor_updated {
                            let _ = shell.push_built_in_webview_snapshot_if_active(true);
                        }
                    }
                    Err(err) => {
                        if shell.bridges_config.usage_pill_enabled
                            && matches!(
                                active_provider,
                                QuotaProvider::Claude
                                    | QuotaProvider::Antigravity
                                    | QuotaProvider::Codex
                            )
                        {
                            let (_, log_error) = CachedHostUsage::record_failure(
                                &mut shell.status_bar_usage_by_host,
                                (active_host_id.clone(), active_provider),
                                err.to_string(),
                                current_epoch_secs(),
                                poll_now,
                            );
                            if let Some(message) = log_error {
                                eprintln!(
                                    "owo-mux full refresh probe failed for `{active_host_id}`: {message}"
                                );
                            }
                        } else {
                            eprintln!(
                                "owo-mux full refresh probe failed for `{active_host_id}`: {err}"
                            );
                        }
                        let mut monitor_updated = false;
                        if let Some(monitor) = shell.system_monitor.as_mut()
                            && monitor.selected_host_id() == &active_host_id
                        {
                            monitor.apply_error(active_host_id.clone(), err.to_string());
                            monitor_updated = true;
                        }
                        shell.sync_status_bar_usage_poll_task(cx);
                        shell.notify_panels(
                            route_panel_dirty_mask(FrameDirtyInputs {
                                status_bar_changed: true,
                                ..Default::default()
                            }),
                            cx,
                        );
                        if monitor_updated {
                            let _ = shell.push_built_in_webview_snapshot_if_active(true);
                        }
                    }
                }
            });
        }));
    }

    /// Toggles developer Debug Mode, persists `settings.json` atomically, and updates status bar chrome.
    pub(crate) fn toggle_debug_mode(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.debug_mode;
        self.set_debug_mode(next, cx);
    }

    /// Sets developer Debug Mode on both `AppSettings` and `CockpitController`, persisting cleanly with 0 Hz idle overhead when off.
    pub(crate) fn set_debug_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.app_settings.debug_mode == enabled && self.runtime.debug_mode() == enabled {
            return;
        }
        self.app_settings.debug_mode = enabled;
        self.runtime.set_debug_mode(enabled);
        if !enabled {
            self.debug_hud_open = false;
            self.debug_hud_next_refresh_ms = None;
            self.debug_benchmark_running = false;
            self.debug_benchmark_task = None;
            self.debug_benchmark_generation = self.debug_benchmark_generation.wrapping_add(1);
            self.debug_frame_timings.clear();
            self.debug_pty_tracker.clear();
        }
        self.persist_settings_now();
        self.reschedule_deadline_timer(cx);
        self.notify_panels(
            PanelDirtyMask::STATUS_BAR.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        cx.notify();
    }

    /// Toggles the Minecraft F3-style Debug HUD overlay when `debug_mode == true` (no-op when off).
    pub(crate) fn toggle_debug_hud(&mut self, cx: &mut Context<Self>) {
        if !self.app_settings.debug_mode {
            return;
        }
        self.set_debug_hud_open(!self.debug_hud_open, cx);
    }

    /// Explicitly opens or closes the Minecraft F3-style Debug HUD overlay, arming or disarming the 4 Hz HUD refresh timer (`0 Hz` when hidden).
    pub(crate) fn set_debug_hud_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let effective_open = open && self.app_settings.debug_mode;
        if self.debug_hud_open == effective_open {
            return;
        }
        self.debug_hud_open = effective_open;
        if !effective_open {
            self.debug_hud_next_refresh_ms = None;
        } else if !self.sim_mode {
            self.debug_hud_next_refresh_ms = Some(
                self.elapsed_ms()
                    .saturating_add(DEBUG_HUD_REFRESH_INTERVAL_MS),
            );
        }
        self.reschedule_deadline_timer(cx);
        self.notify_panels(
            PanelDirtyMask::STATUS_BAR.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        cx.notify();
    }

    /// Runs the 4-workload core benchmark suite off the GPUI UI thread and updates the F3 HUD when complete.
    pub(crate) fn trigger_debug_benchmark(&mut self, cx: &mut Context<Self>) {
        if !self.app_settings.debug_mode || self.debug_benchmark_running {
            return;
        }
        if !self.debug_hud_open {
            self.set_debug_hud_open(true, cx);
        }
        if self.sim_mode {
            match run_ghostty_debug_benchmark_suite() {
                Ok(report) => self.debug_benchmark_report = Some(report),
                Err(err) => eprintln!("owo-mux: debug benchmark failed: {err}"),
            }
            self.notify_panels(PanelDirtyMask::SHELL_CHROME, cx);
            return;
        }
        self.debug_benchmark_running = true;
        self.debug_benchmark_generation = self.debug_benchmark_generation.wrapping_add(1);
        let generation = self.debug_benchmark_generation;
        self.notify_panels(PanelDirtyMask::SHELL_CHROME, cx);
        let task = cx.spawn(async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move { run_ghostty_debug_benchmark_suite() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.debug_benchmark_generation != generation || !shell.app_settings.debug_mode
                {
                    return;
                }
                shell.debug_benchmark_running = false;
                shell.debug_benchmark_task = None;
                match report {
                    Ok(report) => shell.debug_benchmark_report = Some(report),
                    Err(err) => eprintln!("owo-mux: debug benchmark failed: {err}"),
                }
                shell.notify_panels(PanelDirtyMask::SHELL_CHROME, cx);
            });
        });
        self.debug_benchmark_task = Some(task);
    }

    /// Records a user-visible error banner and writes a structured `ERROR` entry to `owo-mux.log`.
    pub(crate) fn set_last_error(&mut self, source: &str, message: impl Into<String>) {
        let message = message.into();
        let active_session = self.runtime.controller().active_session_id();
        let host_id = active_session
            .and_then(|id| self.runtime.controller().session(id))
            .map(|session| session.host_id.as_str());
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Error,
            source,
            active_session,
            host_id,
            &message,
        );
        self.last_error = Some(message);
    }

    /// Projects live frame pacing, VT pipeline metrics, subsystems, and active-host stats into a pure `DebugHudSnapshot`.
    pub(super) fn build_debug_hud_snapshot(&self, now_ms: u64) -> DebugHudSnapshot {
        let controller = self.runtime.controller();
        let active_session = controller
            .active_session_id()
            .and_then(|id| controller.session(id));
        let active_session_title = active_session
            .map(|session| session.title.clone())
            .unwrap_or_else(|| "none".into());
        let active_host_id = active_session
            .map(|session| session.host_id.clone())
            .unwrap_or_else(|| HostId::new("local"));
        let active_host = controller
            .hosts()
            .iter()
            .find(|host| host.id == active_host_id);
        let active_host_label = active_host
            .map(|host| host.label.clone())
            .unwrap_or_else(|| active_host_id.to_string());
        let remote_latency_ms = {
            #[cfg(any(test, feature = "sim-harness"))]
            {
                self.debug_sim_remote_latency_ms
            }
            #[cfg(not(any(test, feature = "sim-harness")))]
            {
                None
            }
        };
        let viewport_size = self.runtime.viewport_size();
        let ambient_visible = self.ambient_sliver.is_visible();
        let ambient_preset_label = if ambient_visible {
            self.ambient_sliver.preset().label().to_string()
        } else {
            "Hidden".into()
        };
        let ambient_hz = if ambient_visible {
            AMBIENT_TARGET_FPS
        } else {
            0
        };
        let center_stage_kind = match self.center_webview.active_view() {
            owo_mux_core::CenterStageView::Terminal => "Terminal".into(),
            owo_mux_core::CenterStageView::WebViewSession { target, .. } => {
                format!("OwO UI ({})", target.surface.as_str())
            }
            owo_mux_core::CenterStageView::BuiltInWebViewSession { surface, .. } => {
                format!("Built-in ({})", surface.slug())
            }
            owo_mux_core::CenterStageView::Artifact { .. } => "Artifact".into(),
        };
        let right_drawer_plugin = match controller.active_right_drawer_tab() {
            None => "Hidden".into(),
            Some(tab) => match self.active_context_override.as_ref() {
                Some(ContextPluginId::Helper) => "Helper".into(),
                Some(ContextPluginId::Wasm(id)) => format!("WASM ({id})"),
                _ => match tab {
                    RightDrawerTab::Tickets => "Tickets".into(),
                    RightDrawerTab::Artifact => "Artifacts".into(),
                    RightDrawerTab::Transcripts => "Dictation".into(),
                },
            },
        };
        let host_metrics = {
            #[cfg(any(test, feature = "sim-harness"))]
            {
                if self.sim_mode {
                    self.sim_system_metrics.get(&active_host_id)
                } else {
                    self.last_system_metrics_by_host.get(&active_host_id)
                }
            }
            #[cfg(not(any(test, feature = "sim-harness")))]
            {
                self.last_system_metrics_by_host.get(&active_host_id)
            }
        };
        let root_disk = host_metrics.and_then(|m| {
            m.storage
                .iter()
                .find(|vol| vol.mount_point == "/")
                .or_else(|| m.storage.first())
        });

        DebugHudSnapshot {
            frame_summary: self.debug_frame_timings.summary(),
            recent_bars: self.debug_frame_timings.recent_bars(DEBUG_HUD_BAR_COUNT),
            active_session_title,
            active_host_label,
            pty_throughput_kb_s: self.debug_pty_tracker.throughput_kb_per_sec(now_ms),
            last_vt_parse_us: self.debug_pty_tracker.last_vt_parse_us(),
            grid_cols: viewport_size.cols(),
            grid_rows: viewport_size.rows(),
            active_sessions_count: controller.sessions().len(),
            remote_latency_ms,
            echo_latency: controller
                .active_session_id()
                .and_then(|id| self.runtime.session_backend().echo_latency(id)),
            ambient_preset_label,
            ambient_hz,
            center_stage_kind,
            right_drawer_plugin,
            host_cpu_percent: host_metrics.map(|m| m.cpu.global_percent),
            host_ram_used_bytes: host_metrics.map(|m| m.memory.ram_used_bytes),
            host_ram_total_bytes: host_metrics.map(|m| m.memory.ram_total_bytes),
            host_disk_used_bytes: root_disk.map(|d| d.used_bytes),
            host_disk_total_bytes: root_disk.map(|d| d.total_bytes),
            benchmark_running: self.debug_benchmark_running,
            latest_benchmark: self.debug_benchmark_report.clone(),
            error_count: owo_mux_core::error_count(),
            latest_error: owo_mux_core::recent_log_lines(1, Some(owo_mux_core::LogLevel::Error))
                .into_iter()
                .next()
                .map(|line| {
                    line.split_once(" msg=")
                        .map(|(_, msg)| msg.to_string())
                        .unwrap_or(line)
                })
                .or_else(|| self.last_error.clone()),
        }
    }

    /// Applies a partial `StatusBarSettingsUpdate` (shared by MCP/CLI `update_settings`), persists `settings.json`, and syncs the 0 Hz / 10 s background usage poller (`RULE-027`).
    pub(crate) fn apply_status_bar_settings_update(
        &mut self,
        update: StatusBarSettingsUpdate,
        cx: &mut Context<Self>,
    ) {
        let before = self.app_settings.status_bar;
        update.apply_to(&mut self.app_settings.status_bar);
        if self.app_settings.status_bar == before {
            return;
        }
        self.persist_settings_now();
        self.sync_status_bar_usage_poll_task(cx);
        self.maybe_refresh_active_daily_audit(false, cx);
        if !self.is_status_bar_audit_pill_visible() {
            self.status_bar_breathing_next_ms = None;
        }
        self.reschedule_deadline_timer(cx);
        self.notify_panels(PanelDirtyMask::STATUS_BAR, cx);
        cx.notify();
    }

    /// Returns `true` when the Bottom Status Bar should refresh CPU/RAM/Disk stats for the active Host (0 Hz when hidden or inactive).
    pub(super) fn status_bar_needs_system_metrics_polling(&self) -> bool {
        self.window_is_active
            && self.app_settings.status_bar.visible
            && self.app_settings.status_bar.show_system_summary
    }

    /// Returns the isolated `QuotaProvider` namespace for the active Session (`QuotaProvider::None` when idle or no Session is active).
    pub(super) fn active_status_bar_quota_provider(&self) -> QuotaProvider {
        let controller = self.runtime.controller();
        controller
            .active_session_id()
            .and_then(|id| controller.session(id))
            .map(|session| quota_provider_for_agent(session.detected_agent))
            .unwrap_or(QuotaProvider::None)
    }

    /// Returns `true` when the active status-bar poll target (`host`, `provider`, `session`) or
    /// polling eligibility changed since `status_bar_usage_poll_task` was last synced, preventing
    /// frequent `chrome_dirty` ticks (e.g. spinner OSC titles) from cancelling in-flight probes.
    pub(super) fn status_bar_usage_poll_target_changed(&self) -> bool {
        let needs_polling = self.status_bar_needs_usage_polling();
        let current = (
            self.status_bar_usage_poll_host_id.as_ref(),
            self.status_bar_usage_poll_provider,
            self.status_bar_usage_poll_session_id,
        );
        if !needs_polling {
            return status_bar_poll_target_changed(
                false,
                self.status_bar_usage_poll_task.is_some(),
                current,
                None,
            );
        }
        let target_host_id = self.active_status_bar_host_id();
        let target_provider = self.active_status_bar_quota_provider();
        let active_structured_session_id = self
            .active_structured_context_target()
            .map(|(session_id, _)| session_id);
        status_bar_poll_target_changed(
            true,
            self.status_bar_usage_poll_task.is_some(),
            current,
            Some((
                &target_host_id,
                target_provider,
                active_structured_session_id,
            )),
        )
    }

    /// Returns `true` when the Bottom Status Bar should refresh plan usage for `(target_host_id, provider)`.
    pub(super) fn status_bar_needs_plan_usage_polling(
        &self,
        target_host_id: &HostId,
        provider: QuotaProvider,
    ) -> bool {
        if !self.bridges_config.usage_pill_enabled
            || !self.app_settings.status_bar.needs_usage_cache()
        {
            return false;
        }
        let is_local_host = target_host_id == self.runtime.local_host_id();
        let local_cache_present = is_local_host
            && provider == QuotaProvider::Claude
            && local_usage_cache_file_present(self.bridges_config.usage_tsv_path.as_deref());
        let has_active_structured_target = is_local_host
            && provider == QuotaProvider::Claude
            && self.active_structured_context_target().is_some();
        should_poll_plan_usage_for_provider(
            true,
            true,
            is_local_host,
            provider,
            local_cache_present,
            has_active_structured_target,
        )
    }

    /// Returns `true` when `next` changes the rounded CPU %, RAM %, or primary Disk % rendered in the Bottom Status Bar.
    pub(super) fn status_bar_system_metrics_changed(
        previous: Option<&owo_mux_core::SystemMetricsSnapshot>,
        next: &owo_mux_core::SystemMetricsSnapshot,
    ) -> bool {
        let summary = |snap: &owo_mux_core::SystemMetricsSnapshot| {
            let cpu = snap
                .cpu
                .global_percent
                .is_finite()
                .then(|| owo_mux_core::normalize_plan_percent(snap.cpu.global_percent));
            let ram = (snap.memory.ram_total_bytes > 0)
                .then(|| owo_mux_core::normalize_plan_percent(snap.memory.ram_percent()));
            let disk = snap
                .storage
                .iter()
                .find(|vol| vol.mount_point == "/" && vol.total_bytes > 0)
                .or_else(|| snap.storage.iter().find(|vol| vol.total_bytes > 0))
                .map(|vol| owo_mux_core::normalize_plan_percent(vol.used_percent()));
            (cpu, ram, disk)
        };
        previous.map(summary) != Some(summary(next))
    }

    /// Returns `true` strictly when the background status-bar/sidebar refresher should run (0 Hz when window inactive or idle).
    pub(super) fn status_bar_needs_usage_polling(&self) -> bool {
        if !self.window_is_active {
            return false;
        }
        if !self.app_settings.status_bar.visible {
            return self.has_unfocused_local_structured_context_targets();
        }
        if self.app_settings.status_bar.show_system_summary
            || self.active_structured_context_target().is_some()
            || self.has_unfocused_local_structured_context_targets()
        {
            return true;
        }
        let target_host_id = self.active_status_bar_host_id();
        let target_provider = self.active_status_bar_quota_provider();
        self.status_bar_needs_plan_usage_polling(&target_host_id, target_provider)
    }

    /// Returns `true` when at least one unfocused local Session runs a structured-store coding agent with a known working directory.
    pub(super) fn has_unfocused_local_structured_context_targets(&self) -> bool {
        let controller = self.runtime.controller();
        let active_session_id = controller.active_session_id();
        let local_host_id = self.runtime.local_host_id();
        controller.sessions().iter().any(|session| {
            Some(session.id) != active_session_id
                && &session.host_id == local_host_id
                && Self::supports_structured_context_probe(session.detected_agent)
                && session
                    .working_directory
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|dir| !dir.is_empty())
        })
    }

    /// Collects all unfocused local agent Sessions that support structured-store context probing.
    pub(super) fn unfocused_local_structured_context_targets(
        &self,
    ) -> Vec<(SessionId, AgentProbeTarget)> {
        let controller = self.runtime.controller();
        let active_session_id = controller.active_session_id();
        let local_host_id = self.runtime.local_host_id();
        controller
            .sessions()
            .iter()
            .filter(|session| {
                Some(session.id) != active_session_id
                    && &session.host_id == local_host_id
                    && Self::supports_structured_context_probe(session.detected_agent)
            })
            .filter_map(|session| self.agent_probe_target_for_session(session.id))
            .collect()
    }

    /// Collects up to `UNFOCUSED_AGENT_CONTEXT_MAX_PER_TICK` unfocused local agent Sessions due for a periodic structured-context refresh.
    pub(super) fn due_unfocused_local_structured_context_targets(
        &self,
        now: Instant,
    ) -> Vec<(SessionId, AgentProbeTarget)> {
        select_due_unfocused_local_agent_targets(
            self.unfocused_local_structured_context_targets(),
            &self.status_bar_agent_context_polled_at,
            now,
            UNFOCUSED_AGENT_CONTEXT_REFRESH_INTERVAL,
            UNFOCUSED_AGENT_CONTEXT_MAX_PER_TICK,
        )
    }

    /// Returns the Host ID of the currently active Session, falling back to the local Host when no Session is active.
    pub(super) fn active_status_bar_host_id(&self) -> HostId {
        let controller = self.runtime.controller();
        controller
            .active_session_id()
            .and_then(|id| controller.session(id))
            .map(|session| session.host_id.clone())
            .unwrap_or_else(|| self.runtime.local_host_id().clone())
    }

    /// Returns `(session_id, AgentProbeTarget)` for the active Session when the status bar is visible
    /// and it runs a structured-store coding agent (`agy`, `codex`, `claude`, `gemini`) with a known working directory.
    pub(super) fn active_structured_context_target(&self) -> Option<(SessionId, AgentProbeTarget)> {
        if !self.app_settings.status_bar.visible {
            return None;
        }
        let session_id = self.runtime.controller().active_session_id()?;
        let (_, probe) = self.agent_probe_target_for_session(session_id)?;
        let wants_probe = self.app_settings.status_bar.show_context_window
            || (matches!(
                probe.agent,
                DetectedAgentKind::Codex | DetectedAgentKind::ClaudeCode
            ) && self.bridges_config.usage_pill_enabled
                && self.app_settings.status_bar.needs_usage_cache());
        wants_probe.then_some((session_id, probe))
    }

    /// Invalidates cached Bottom Status Bar throttle and staleness state for the active Host and Session.
    pub(super) fn invalidate_active_status_bar_caches(&mut self, expire_host_usage_throttle: bool) {
        let active_host_id = self.active_status_bar_host_id();
        let active_session_id = self.runtime.controller().active_session_id();
        invalidate_status_bar_reload_caches(
            StatusBarReloadTarget {
                active_host_id: &active_host_id,
                active_session_id,
                expire_host_usage_throttle,
            },
            StatusBarReloadCaches {
                usage_by_host: &mut self.status_bar_usage_by_host,
                agent_context_polled_at: &mut self.status_bar_agent_context_polled_at,
                claude_hook_seen_by_session: &mut self.claude_hook_seen_by_session,
                last_claude_hook_poll_ms: &mut self.last_claude_hook_poll_ms,
            },
            Instant::now(),
            Duration::from_millis(STATUS_BAR_USAGE_REFRESH_INTERVAL_MS),
        );
    }

    /// Immediately reloads Bottom Status Bar state and probes for the newly active Session while preserving 0 Hz idle guarantees and remote SSH host throttles.
    pub(super) fn reload_status_bar_for_active_session(&mut self, cx: &mut Context<Self>) {
        let is_local_host = self.active_status_bar_host_id() == *self.runtime.local_host_id();
        self.invalidate_active_status_bar_caches(is_local_host);
        let hook_changed = self.poll_local_claude_hook_telemetry(self.elapsed_ms());
        self.sync_status_bar_usage_poll_task_inner(is_local_host, cx);
        self.maybe_refresh_active_daily_audit(false, cx);
        if !self.is_status_bar_audit_pill_visible() {
            self.status_bar_breathing_next_ms = None;
        }
        self.reschedule_deadline_timer_if_sooner(cx);
        self.notify_panels(
            route_panel_dirty_mask(FrameDirtyInputs {
                chrome_dirty: hook_changed,
                status_bar_changed: true,
                ..Default::default()
            }),
            cx,
        );
    }

    /// Starts, retargets, or stops the Utility-QoS background status-bar and unfocused-agent poller, guaranteeing 0 Hz when window inactive.
    pub(super) fn sync_status_bar_usage_poll_task(&mut self, cx: &mut Context<Self>) {
        self.sync_status_bar_usage_poll_task_inner(false, cx);
    }

    /// Internal status-bar poller lifecycle reconciler supporting normal deduped syncs and forced immediate reloads.
    fn sync_status_bar_usage_poll_task_inner(
        &mut self,
        force_immediate: bool,
        cx: &mut Context<Self>,
    ) {
        if self.sim_mode {
            self.status_bar_usage_poll_task = None;
            self.status_bar_usage_poll_host_id = None;
            self.status_bar_usage_poll_provider = None;
            self.status_bar_usage_poll_session_id = None;
            return;
        }
        if !self.status_bar_needs_usage_polling() {
            self.status_bar_usage_poll_task = None;
            self.status_bar_usage_poll_host_id = None;
            self.status_bar_usage_poll_provider = None;
            self.status_bar_usage_poll_session_id = None;
            self.status_bar_usage_poll_generation =
                self.status_bar_usage_poll_generation.wrapping_add(1);
            return;
        }
        let target_host_id = self.active_status_bar_host_id();
        let target_provider = self.active_status_bar_quota_provider();
        let active_structured_session_id = self
            .active_structured_context_target()
            .map(|(session_id, _)| session_id);
        let status_bar_visible = self.app_settings.status_bar.visible;
        let needs_initial_metrics = status_bar_visible
            && self.app_settings.status_bar.show_system_summary
            && !self
                .last_system_metrics_by_host
                .contains_key(&target_host_id);
        let needs_initial_usage = status_bar_visible
            && self.status_bar_needs_plan_usage_polling(&target_host_id, target_provider)
            && !self
                .status_bar_usage_by_host
                .contains_key(&(target_host_id.clone(), target_provider));
        let needs_initial_context = active_structured_session_id.is_some_and(|session_id| {
            !self
                .status_bar_agent_context_by_session
                .contains_key(&session_id)
        });
        let target_matches = self.status_bar_usage_poll_host_id.as_ref() == Some(&target_host_id)
            && self.status_bar_usage_poll_provider == Some(target_provider)
            && self.status_bar_usage_poll_session_id == active_structured_session_id;
        let needs_initial_data =
            needs_initial_metrics || needs_initial_usage || needs_initial_context;
        let interval = Duration::from_millis(STATUS_BAR_USAGE_REFRESH_INTERVAL_MS);
        let now = Instant::now();
        let remaining_throttle = self
            .status_bar_usage_by_host
            .get(&(target_host_id.clone(), target_provider))
            .and_then(|cached| cached.remaining_throttle_delay(interval, now));
        let initial_delay = match plan_status_bar_poll_sync(
            force_immediate,
            self.status_bar_usage_poll_task.is_some(),
            target_matches,
            needs_initial_data,
            remaining_throttle,
        ) {
            StatusBarPollSyncPlan::SkipUnchanged => return,
            StatusBarPollSyncPlan::StartImmediate => None,
            StatusBarPollSyncPlan::StartAfterDelay(delay) => Some(delay),
        };
        let Some(target) = self.build_metrics_host_target(&target_host_id) else {
            self.status_bar_usage_poll_task = None;
            self.status_bar_usage_poll_host_id = None;
            self.status_bar_usage_poll_provider = None;
            self.status_bar_usage_poll_session_id = None;
            self.status_bar_usage_poll_generation =
                self.status_bar_usage_poll_generation.wrapping_add(1);
            return;
        };

        self.status_bar_usage_poll_generation =
            self.status_bar_usage_poll_generation.wrapping_add(1);
        let generation = self.status_bar_usage_poll_generation;
        self.status_bar_usage_poll_host_id = Some(target_host_id.clone());
        self.status_bar_usage_poll_provider = Some(target_provider);
        self.status_bar_usage_poll_session_id = active_structured_session_id;

        let usage_override = self.bridges_config.usage_tsv_path.clone();
        self.status_bar_usage_poll_task = Some(cx.spawn(async move |this, cx| {
            let mut force_notify_first_poll = force_immediate;
            if let Some(delay) = initial_delay
                && !delay.is_zero()
            {
                cx.background_executor().timer(delay).await;
            }
            loop {
                let target_for_poll = target.clone();
                let Ok((
                    poll_provider,
                    active_agent_target,
                    unfocused_targets,
                    need_metrics,
                    need_usage,
                    prev_cpu_ticks,
                )) = this.read_with(cx, |shell, _| {
                    let provider = shell.active_status_bar_quota_provider();
                    let agent_target = shell.active_structured_context_target();
                    let unfocused =
                        shell.due_unfocused_local_structured_context_targets(Instant::now());
                    let want_metrics = shell.status_bar_needs_system_metrics_polling()
                        && !shell.is_system_monitor_polling_host(&target_host_id);
                    let want_usage = shell.app_settings.status_bar.visible
                        && shell.status_bar_needs_plan_usage_polling(&target_host_id, provider);
                    let prev_ticks = shell
                        .last_system_metrics_by_host
                        .get(&target_host_id)
                        .and_then(|snap| snap.raw_cpu_ticks.clone());
                    (
                        provider,
                        agent_target,
                        unfocused,
                        want_metrics,
                        want_usage,
                        prev_ticks,
                    )
                })
                else {
                    break;
                };
                let probe_for_poll = active_agent_target.as_ref().map(|(_, probe)| probe.clone());
                let override_for_poll = usage_override.clone();
                struct StatusBarPollOutcome {
                    snapshot: Option<owo_mux_core::SystemMetricsSnapshot>,
                    quota: Option<(ProviderQuotaResult, i64)>,
                    agent_context: Option<AgentContextSnapshot>,
                }
                let (result, unfocused_contexts): (
                    Result<StatusBarPollOutcome, CoreError>,
                    Vec<PolledLocalAgentContext>,
                ) = if need_metrics {
                    spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                        let host_outcome = collect_status_bar_metrics_for_host_and_agent(
                            &target_for_poll,
                            prev_cpu_ticks.as_ref(),
                            poll_provider,
                            need_usage,
                            probe_for_poll.as_ref(),
                            override_for_poll.as_deref(),
                        )
                        .map(|(snapshot, quota, agent_context)| {
                            let epoch = snapshot.collected_at_epoch_secs;
                            StatusBarPollOutcome {
                                snapshot: Some(snapshot),
                                quota: need_usage.then_some((quota, epoch)),
                                agent_context,
                            }
                        });
                        let unfocused_contexts =
                            probe_local_agent_contexts(unfocused_targets, current_epoch_secs());
                        (host_outcome, unfocused_contexts)
                    })
                    .await
                } else if need_usage || probe_for_poll.is_some() {
                    spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                        let host_outcome = collect_provider_usage_and_agent_context_for_host(
                            &target_for_poll,
                            poll_provider,
                            need_usage,
                            probe_for_poll.as_ref(),
                            override_for_poll.as_deref(),
                        )
                        .map(|(quota, epoch, agent_context)| StatusBarPollOutcome {
                            snapshot: None,
                            quota: need_usage.then_some((quota, epoch)),
                            agent_context,
                        });
                        let unfocused_contexts =
                            probe_local_agent_contexts(unfocused_targets, current_epoch_secs());
                        (host_outcome, unfocused_contexts)
                    })
                    .await
                } else if !unfocused_targets.is_empty() {
                    spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                        let unfocused_contexts =
                            probe_local_agent_contexts(unfocused_targets, current_epoch_secs());
                        (
                            Ok(StatusBarPollOutcome {
                                snapshot: None,
                                quota: None,
                                agent_context: None,
                            }),
                            unfocused_contexts,
                        )
                    })
                    .await
                } else {
                    (
                        Ok(StatusBarPollOutcome {
                            snapshot: None,
                            quota: None,
                            agent_context: None,
                        }),
                        Vec::new(),
                    )
                };

                let keep_polling = this.update(cx, |shell, cx| {
                    if shell.status_bar_usage_poll_generation != generation {
                        return false;
                    }
                    if !shell.status_bar_needs_usage_polling() {
                        shell.status_bar_usage_poll_task = None;
                        shell.status_bar_usage_poll_host_id = None;
                        shell.status_bar_usage_poll_provider = None;
                        shell.status_bar_usage_poll_session_id = None;
                        return false;
                    }
                    let poll_now = Instant::now();
                    shell
                        .status_bar_agent_context_by_session
                        .retain(|session_id, _| {
                            shell.runtime.controller().session(*session_id).is_some()
                        });
                    shell
                        .status_bar_agent_context_polled_at
                        .retain(|session_id, _| {
                            shell.runtime.controller().session(*session_id).is_some()
                        });
                    let mut unfocused_context_changed = false;
                    let mut unfocused_telemetry_changed = false;
                    for (session_id, polled_agent, polled_cwd, next_ctx) in unfocused_contexts {
                        let (ctx_changed, tel_changed) = shell.apply_polled_agent_context(
                            session_id,
                            polled_agent,
                            &polled_cwd,
                            next_ctx,
                            poll_now,
                        );
                        unfocused_context_changed |= ctx_changed;
                        unfocused_telemetry_changed |= tel_changed;
                    }
                    match result {
                        Ok(StatusBarPollOutcome {
                            snapshot: maybe_snapshot,
                            quota: maybe_quota,
                            agent_context: next_agent_context,
                        }) => {
                            let mut metrics_changed = false;
                            if let Some(snapshot) = maybe_snapshot {
                                metrics_changed = Self::status_bar_system_metrics_changed(
                                    shell.last_system_metrics_by_host.get(&target_host_id),
                                    &snapshot,
                                );
                                shell
                                    .last_system_metrics_by_host
                                    .insert(target_host_id.clone(), snapshot);
                            }
                            let usage_changed = match maybe_quota {
                                Some((ProviderQuotaResult::Claude(next_state), next_epoch_secs)) => {
                                    CachedHostUsage::record_success(
                                        &mut shell.status_bar_usage_by_host,
                                        (target_host_id.clone(), QuotaProvider::Claude),
                                        next_state,
                                        next_epoch_secs,
                                        poll_now,
                                    )
                                }
                                Some((
                                    ProviderQuotaResult::Antigravity(next_snapshot),
                                    next_epoch_secs,
                                )) => CachedHostUsage::record_agy_success(
                                    &mut shell.status_bar_usage_by_host,
                                    target_host_id.clone(),
                                    next_snapshot,
                                    next_epoch_secs,
                                    poll_now,
                                ),
                                Some((ProviderQuotaResult::Codex(next_state), next_epoch_secs)) => {
                                    CachedHostUsage::record_success(
                                        &mut shell.status_bar_usage_by_host,
                                        (target_host_id.clone(), QuotaProvider::Codex),
                                        next_state,
                                        next_epoch_secs,
                                        poll_now,
                                    )
                                }
                                Some((ProviderQuotaResult::None, _)) => false,
                                None if !need_usage
                                    && shell.app_settings.status_bar.visible
                                    && poll_provider == QuotaProvider::Claude
                                    && target_host_id == *shell.runtime.local_host_id()
                                    && shell.bridges_config.usage_pill_enabled
                                    && shell.app_settings.status_bar.needs_usage_cache()
                                    && !shell.is_system_monitor_polling_host(&target_host_id) =>
                                {
                                    CachedHostUsage::record_success(
                                        &mut shell.status_bar_usage_by_host,
                                        (target_host_id.clone(), QuotaProvider::Claude),
                                        UsageCacheState::Missing,
                                        current_epoch_secs(),
                                        poll_now,
                                    )
                                }
                                None => false,
                            };
                            let mut context_changed = unfocused_context_changed;
                            let mut telemetry_changed = unfocused_telemetry_changed;
                            if let Some((polled_session_id, probe)) = active_agent_target {
                                let (ctx_changed, tel_changed) = shell.apply_polled_agent_context(
                                    polled_session_id,
                                    probe.agent,
                                    &probe.cwd,
                                    next_agent_context,
                                    poll_now,
                                );
                                context_changed |= ctx_changed;
                                telemetry_changed |= tel_changed;
                            }
                            let force_notify = force_notify_first_poll;
                            force_notify_first_poll = false;
                            if force_notify
                                || metrics_changed
                                || usage_changed
                                || context_changed
                                || telemetry_changed
                            {
                                shell.notify_panels(
                                    route_panel_dirty_mask(FrameDirtyInputs {
                                        chrome_dirty: telemetry_changed,
                                        status_bar_changed: true,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                            }
                        }
                        Err(err) => {
                            let force_notify = force_notify_first_poll;
                            force_notify_first_poll = false;
                            let (changed, log_error) = if matches!(
                                poll_provider,
                                QuotaProvider::Claude
                                    | QuotaProvider::Antigravity
                                    | QuotaProvider::Codex
                            ) {
                                CachedHostUsage::record_failure(
                                    &mut shell.status_bar_usage_by_host,
                                    (target_host_id.clone(), poll_provider),
                                    err.to_string(),
                                    current_epoch_secs(),
                                    poll_now,
                                )
                            } else {
                                (false, Some(err.to_string()))
                            };
                            if let Some(message) = log_error {
                                eprintln!(
                                    "owo-mux status bar usage probe failed for `{target_host_id}`: {message}"
                                );
                            }
                            if force_notify
                                || changed
                                || unfocused_context_changed
                                || unfocused_telemetry_changed
                            {
                                shell.notify_panels(
                                    route_panel_dirty_mask(FrameDirtyInputs {
                                        chrome_dirty: unfocused_telemetry_changed,
                                        status_bar_changed: force_notify
                                            || changed
                                            || unfocused_context_changed,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                            }
                        }
                    }
                    true
                });
                if !matches!(keep_polling, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(interval).await;
            }
        }));
    }

    /// Applies a partial `NotificationSettingsUpdate`, reconciles active toast timers, persists `settings.json`, and reschedules deadlines (`RULE-027`).
    pub(super) fn apply_notification_settings_update(
        &mut self,
        update: NotificationSettingsUpdate,
        cx: &mut Context<Self>,
    ) {
        let before = self.app_settings.notifications;
        update.apply_to(&mut self.app_settings.notifications);
        if self.app_settings.notifications == before {
            return;
        }
        let now_ms = self.elapsed_ms();
        self.toasts
            .on_settings_updated(&self.app_settings.notifications, now_ms);
        self.persist_settings_now();
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Pushes a toast request through `ToastCenter`, rescheduling the 0 Hz deadline timer when an auto-dismiss deadline becomes active.
    pub(super) fn push_toast(
        &mut self,
        request: ToastRequest,
        cx: &mut Context<Self>,
    ) -> ToastPushOutcome {
        let now_ms = self.elapsed_ms();
        let outcome = self.toasts.push(
            request,
            &self.app_settings.notifications,
            now_ms,
            &mut self.bell_player,
        );
        if outcome.shown {
            self.reschedule_deadline_timer_if_sooner(cx);
            cx.notify();
        }
        outcome
    }

    /// Surfaces any newly recorded `last_error` as a deduplicated bottom-right Error toast (attaching `"Configure"` on Host errors).
    pub(super) fn sync_last_error_toast(&mut self, now_ms: u64) -> bool {
        sync_last_error_toast_into(
            &self.last_error,
            &mut self.last_toasted_error,
            &mut self.toasts,
            &self.app_settings.notifications,
            now_ms,
            &mut self.bell_player,
        )
    }

    /// Handles a click on a toast card body: focuses the target Session for `NeedsAttention` toasts and dismisses the toast.
    pub(crate) fn handle_toast_body_click(
        &mut self,
        toast_id: ToastId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(outcome) = self.toasts.click_toast(toast_id) else {
            return;
        };
        self.apply_toast_click_outcome(outcome, window, cx);
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Handles a click on a toast card's action button (such as `"Configure"` on Host errors) and dismisses the toast.
    pub(crate) fn handle_toast_action_click(
        &mut self,
        toast_id: ToastId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(outcome) = self.toasts.trigger_toast_action(toast_id) else {
            return;
        };
        self.apply_toast_click_outcome(outcome, window, cx);
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Dismisses toast `toast_id` from its `×` button without switching Sessions or opening Settings.
    pub(crate) fn dismiss_toast_by_id(&mut self, toast_id: ToastId, cx: &mut Context<Self>) {
        if self.status_line_offer.toast == Some(toast_id)
            && let Some(dir) = self.status_line_offer.dir.as_deref()
            && let Err(err) = std::fs::write(dir.join(STATUS_LINE_DECLINED_MARKER), "")
        {
            eprintln!("owo-mux failed to remember the declined status line offer: {err}");
        }
        if self.toasts.dismiss(toast_id) {
            self.reschedule_deadline_timer(cx);
            cx.notify();
        }
    }

    /// Routes a `ToastClickOutcome` to Session focus, Settings, or Ticket focus (`RULE-027`).
    pub(super) fn apply_toast_click_outcome(
        &mut self,
        outcome: ToastClickOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            ToastClickOutcome::DismissedOnly => {}
            ToastClickOutcome::FocusSession(session_id) => {
                self.focus_session_by_id(session_id, window, cx);
            }
            ToastClickOutcome::OpenSettings => {
                self.open_mux_settings(Some(window), cx);
            }
            ToastClickOutcome::ApproveLidSleepOverride => self.approve_lid_sleep_override(cx),
            ToastClickOutcome::EnableStatusLine => self.enable_status_line(cx),
            ToastClickOutcome::SendRenameSlashCommand { session_id, title } => {
                let command = format!("/rename {title}\r");
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                match self.runtime.send_raw_input(session_id, command.as_bytes()) {
                    Ok(()) => {
                        self.last_error = None;
                        self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
                        self.focus_session_by_id(session_id, window, cx);
                    }
                    Err(err) => {
                        self.set_last_error("cockpit.status_bar", err.to_string());
                    }
                }
                cx.notify();
            }
        }
    }

    /// Offers a 1-click toast to send `/rename <title>` into a running `/rename`-capable agent Session after an inline sidebar rename (`#521`).
    pub(super) fn maybe_offer_agent_rename_sync_toast(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.runtime.controller().session(session_id) else {
            return;
        };
        if !session.user_named
            || session.is_webview()
            || session.is_external_app()
            || !matches!(
                session.status,
                SessionStatus::Running | SessionStatus::NeedsAttention
            )
            || !session
                .detected_agent
                .harness_profile()
                .supports_rename_slash_command
        {
            return;
        }
        let new_title = session.title.clone();
        let agent_label = session.detected_agent.label();
        let request = ToastRequest::new(ToastKind::Info, format!("Sync {agent_label} name?"))
            .with_body(format!("/rename {new_title}"))
            .with_session_id(session_id)
            .with_dedupe_key(format!("rename-sync:{}", session_id.raw()))
            .with_action(ToastActionButton::new(
                "Send /rename",
                ToastAction::SendRenameSlashCommand {
                    session_id,
                    title: new_title,
                },
            ));
        self.push_toast(request, cx);
    }

    /// Launches a workspace preset by slug, showing a summary/error toast and refreshing the Manage view.
    pub(crate) fn launch_workspace_preset_with_toast(
        &mut self,
        slug: &str,
        cx: &mut Context<Self>,
    ) {
        match self.launch_workspace_preset(slug, cx) {
            Ok((created_folders, created_sessions, skipped_sessions)) => {
                let body = format!(
                    "Created {} folder(s), {} session(s) ({} already open)",
                    created_folders.len(),
                    created_sessions.len(),
                    skipped_sessions
                );
                let request =
                    ToastRequest::new(ToastKind::Info, format!("Launched Workspace: {slug}"))
                        .with_body(body);
                let _ = self.push_toast(request, cx);
                self.refresh_open_session_tracker();
            }
            Err(err) => {
                self.set_last_error("cockpit.status_bar", err.to_string());
                let request = ToastRequest::new(
                    ToastKind::Error,
                    format!("Workspace preset `{slug}` failed"),
                )
                .with_body(err.to_string());
                let _ = self.push_toast(request, cx);
            }
        }
        cx.notify();
    }

    /// Saves the current open Sessions to `<slug>.toml`, refreshes the app menu & Manage view, and shows a toast.
    pub(crate) fn save_workspace_preset_with_toast(
        &mut self,
        slug: &str,
        label: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        match self.save_current_workspace_preset(slug, label) {
            Ok((preset, path)) => {
                self.refresh_app_menus(cx);
                self.refresh_open_session_tracker();
                let request = ToastRequest::new(
                    ToastKind::Info,
                    format!("Saved Workspace Preset: {}", preset.slug),
                )
                .with_body(format!(
                    "Saved {} session(s) to {}",
                    preset.sessions.len(),
                    path.display()
                ));
                let _ = self.push_toast(request, cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.status_bar", err.to_string());
                let request = ToastRequest::new(ToastKind::Error, "Couldn't save workspace preset")
                    .with_body(err.to_string());
                let _ = self.push_toast(request, cx);
            }
        }
        cx.notify();
    }

    /// Safely deletes `<slug>.toml`, refreshes the app menu & Manage view, and shows a toast.
    pub(super) fn delete_workspace_preset_with_toast(
        &mut self,
        slug: &str,
        cx: &mut Context<Self>,
    ) {
        let result = match default_workspace_presets_dir() {
            Some(dir) => delete_workspace_preset(&dir, slug)
                .map_err(|err| ControlError::ExecutionFailed(err.to_string())),
            None => Err(ControlError::ExecutionFailed(
                "cannot resolve ~/.config/owo/workspaces directory".into(),
            )),
        };
        match result {
            Ok(path) => {
                self.refresh_app_menus(cx);
                self.refresh_open_session_tracker();
                let request =
                    ToastRequest::new(ToastKind::Info, format!("Deleted Workspace Preset: {slug}"))
                        .with_body(format!("Removed {}", path.display()));
                let _ = self.push_toast(request, cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.status_bar", err.to_string());
                let request = ToastRequest::new(
                    ToastKind::Error,
                    format!("Couldn't delete workspace preset `{slug}`"),
                )
                .with_body(err.to_string());
                let _ = self.push_toast(request, cx);
            }
        }
        cx.notify();
    }

    /// Probe target of `session_id` when it is a local Claude Code pane, whose `--session-id` binds a
    /// transcript Copy as Markdown can read.
    pub(super) fn local_claude_probe_target_for_session(
        &self,
        session_id: Option<SessionId>,
    ) -> Option<AgentProbeTarget> {
        let session_id = session_id?;
        let session = self.runtime.controller().session(session_id)?;
        if session.detected_agent != DetectedAgentKind::ClaudeCode
            || &session.host_id != self.runtime.local_host_id()
        {
            return None;
        }
        self.agent_probe_target_for_session(session_id)
            .map(|(_, target)| target)
    }

    /// Projects the Bottom Status Bar view model when visible and non-empty (`RULE-027`).
    pub(super) fn build_status_bar_view(&self) -> Option<owo_mux_core::StatusBarView> {
        if !self.app_settings.status_bar.visible {
            return None;
        }
        let controller = self.runtime.controller();
        let active_host_id = self.active_status_bar_host_id();
        let active_host_label = controller
            .hosts()
            .iter()
            .find(|host| host.id == active_host_id)
            .map(|host| host.label.as_str());
        let tickets_repo = self
            .tickets
            .current_repo
            .as_ref()
            .map(owo_mux_core::RepoSlug::full_name);
        if let Some(non_terminal_view) = project_non_terminal_status_bar(
            &NonTerminalStatusBarInput {
                center_view: self.center_webview.active_view(),
                active_browser_url: self.center_webview.active_browser_url(),
                workspace_count: controller.folders().len(),
                session_count: controller.sessions().len(),
                theme_label: self.theme_preset.label(),
                active_host_label,
                tickets_repo: tickets_repo.as_deref(),
                tickets_has_error: self.tickets.config_error.is_some()
                    || self.tickets.status_error.is_some(),
                ambient_preset_label: self.ambient_sliver.preset().label(),
            },
        ) {
            return Some(non_terminal_view);
        }
        let active_session = controller
            .active_session_id()
            .and_then(|id| controller.session(id));
        let agent_kind = active_session
            .map(|session| session.detected_agent)
            .unwrap_or(DetectedAgentKind::Shell);
        let primary_telemetry = active_session
            .map(|session| session.telemetry.clone())
            .unwrap_or_default();
        let structured_context = active_session
            .filter(|session| Self::supports_structured_context_probe(session.detected_agent))
            .and_then(|session| self.status_bar_agent_context_by_session.get(&session.id));
        let telemetry =
            merge_session_telemetry_with_structured(primary_telemetry, structured_context);
        let active_provider = quota_provider_for_agent(agent_kind);
        let active_agy_model = (agent_kind == DetectedAgentKind::GeminiAntigravity)
            .then(|| {
                structured_context
                    .and_then(|ctx| ctx.raw_model.as_deref().or(ctx.model_label.as_deref()))
                    .or(telemetry.model_label.as_deref())
            })
            .flatten();
        let (usage_state, usage_now_epoch_secs, quota_pool_badge) = resolve_status_bar_quota(
            &self.status_bar_usage_by_host,
            &active_host_id,
            active_provider,
            active_agy_model,
            current_epoch_secs(),
        );
        let mut effective_status_bar = self.app_settings.status_bar;
        if !self.bridges_config.usage_pill_enabled {
            effective_status_bar.show_5h_quota = false;
            effective_status_bar.show_7d_quota = false;
            effective_status_bar.show_pace = false;
        }
        let system_metrics = self.last_system_metrics_by_host.get(&active_host_id);
        let mut view = project_status_bar_for_agent(
            &StatusBarInput {
                settings: effective_status_bar,
                telemetry,
                usage: &usage_state,
                now_epoch_secs: usage_now_epoch_secs,
                keep_alive_enabled: self.keep_alive.is_enabled(),
                active_host_label,
                system_metrics,
            },
            agent_kind,
            None,
            quota_pool_badge,
        )?;
        let active_cwd = active_session.and_then(|session| session.working_directory.as_deref());
        let is_local_host = controller
            .hosts()
            .iter()
            .find(|host| host.id == active_host_id)
            .is_some_and(|host| matches!(host.kind, owo_mux_core::HostKind::Local));
        let home_dir = is_local_host
            .then(|| std::env::var("HOME").ok())
            .flatten();
        let git_branch = if is_local_host {
            active_cwd.and_then(crate::panels::read_local_git_branch)
        } else {
            None
        };
        view.folder_name = crate::panels::format_status_bar_context_path(
            active_cwd,
            home_dir.as_deref(),
            git_branch.as_deref(),
            effective_status_bar.show_folder,
        );
        view.audit_pill = self.active_status_bar_audit_pill();
        if self.lid_sleep.state.lid_sleep_disabled()
            && let Some(pill) = view.system_pill.as_mut()
        {
            pill.tooltip.push_str(" · Lid sleep off");
        }
        Some(view)
    }

    /// Resolves `(host_id, repo_slug, active_cwd, cache_key)` for the active Session's Daily Audit probe
    /// strictly when a Tickets workspace repository is detected and configured.
    pub(super) fn active_daily_audit_target(
        &self,
    ) -> Option<(HostId, RepoSlug, Option<String>, DailyAuditCacheKey)> {
        let controller = self.runtime.controller();
        let active_session = controller
            .active_session_id()
            .and_then(|id| controller.session(id))?;
        resolve_daily_audit_target(
            active_session.is_external_app(),
            &active_session.host_id,
            active_session.working_directory.as_deref(),
            self.tickets.current_repo.as_ref(),
            self.tickets.config_error.is_some(),
        )
    }

    /// Returns the active Session's projected `StatusBarAuditPill` when visible, enabled, and overdue/due-soon.
    pub(super) fn active_status_bar_audit_pill(&self) -> Option<StatusBarAuditPill> {
        if !self.app_settings.status_bar.allows_audit_button() {
            return None;
        }
        let (_, _, _, key) = self.active_daily_audit_target()?;
        let cached = self.daily_audit_by_key.get(&key)?;
        let probe = cached.result.as_ref()?;
        let status = probe.status.as_ref()?;
        project_status_bar_audit_pill(&probe.repo_label, status)
    }

    /// Returns `true` when the Bottom Status Bar is visible and currently displays a breathing Daily Audit button.
    pub(super) fn is_status_bar_audit_pill_visible(&self) -> bool {
        self.active_status_bar_audit_pill().is_some()
    }

    /// Spawns a deduplicated Utility-QoS probe of `$OWO_HOME/audits/` for the active Session's Host and repo
    /// when missing, stale (`>= 10 min`), or across a midnight rollover (strictly 0 Hz when unfocused or in `sim_mode`).
    pub(super) fn maybe_refresh_active_daily_audit(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.sim_mode
            || !self.window_is_active
            || !self.app_settings.status_bar.allows_audit_button()
        {
            return;
        }
        let Some((host_id, repo, active_cwd, cache_key)) = self.active_daily_audit_target() else {
            return;
        };
        if self.daily_audit_in_flight.contains(&cache_key) {
            return;
        }
        let now_ms = self.elapsed_ms();
        let today_ymd = local_today_ymd();
        if !force
            && !should_refresh_daily_audit_cache(
                self.daily_audit_by_key.get(&cache_key),
                now_ms,
                today_ymd,
            )
        {
            return;
        }
        let Some(target) = self.build_metrics_host_target(&host_id) else {
            return;
        };
        self.daily_audit_in_flight.insert(cache_key.clone());

        cx.spawn(async move |this, cx| {
            let probe_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                collect_daily_audit_status_for_host(&target, Some(&repo), active_cwd.as_deref())
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.daily_audit_in_flight.remove(&cache_key);
                let finished_ms = shell.elapsed_ms();
                match probe_result {
                    Ok(result) => {
                        shell.daily_audit_by_key.insert(
                            cache_key,
                            CachedDailyAuditStatus {
                                result,
                                fetched_at_ms: finished_ms,
                            },
                        );
                        if !shell.is_status_bar_audit_pill_visible() {
                            shell.status_bar_breathing_next_ms = None;
                        }
                        shell.notify_panels(PanelDirtyMask::STATUS_BAR, cx);
                        shell.reschedule_deadline_timer(cx);
                    }
                    Err(err) => {
                        eprintln!(
                            "owo-mux daily audit probe ({}:{}) failed: {err}",
                            cache_key.host_id, cache_key.repo_key
                        );
                        shell
                            .daily_audit_by_key
                            .entry(cache_key)
                            .and_modify(|existing| existing.fetched_at_ms = finished_ms)
                            .or_insert(CachedDailyAuditStatus {
                                result: None,
                                fetched_at_ms: finished_ms,
                            });
                    }
                }
            });
        })
        .detach();
    }

    /// Schedules a single delayed re-probe after clicking the Daily Audit nudge so completed audits hide the button promptly.
    pub(super) fn schedule_post_nudge_daily_audit_reprobe(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        self.daily_audit_reprobe_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(DAILY_AUDIT_POST_NUDGE_REPROBE_DELAY)
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.daily_audit_reprobe_task = None;
                shell.maybe_refresh_active_daily_audit(true, cx);
            });
        }));
    }

    /// Handles a left-click on the Bottom Status Bar Daily Audit button by safely injecting a `RULE-021` prompt nudge
    /// into the active coding-agent Session (with strict guards for external apps, plain shells, exited, and busy runs).
    pub(crate) fn nudge_active_session_daily_audit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.nudge_active_session_daily_audit_inner(Some(window), cx);
    }

    /// Shared daily-audit nudge helper usable with or without a live GPUI `Window`; returns `true` when pasted.
    pub(super) fn nudge_active_session_daily_audit_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pill) = self.active_status_bar_audit_pill() else {
            return false;
        };
        let controller = self.runtime.controller();
        let Some(active_session_id) = controller.active_session_id() else {
            let _ = self.push_toast(
                ToastRequest::new(
                    ToastKind::Info,
                    "Open an agent session first to run the daily audit",
                ),
                cx,
            );
            return false;
        };
        let Some(active_session) = controller.session(active_session_id) else {
            return false;
        };
        let action = plan_daily_audit_nudge_action(
            active_session.is_external_app(),
            active_session.detected_agent,
            active_session.status,
        );
        match action {
            DailyAuditNudgePlan::RejectExternalApp => {
                let _ = self.push_toast(
                    ToastRequest::new(
                        ToastKind::Info,
                        "Active session is an external app — switch to an agent terminal session to nudge the daily audit",
                    ),
                    cx,
                );
                return false;
            }
            DailyAuditNudgePlan::RejectStopped => {
                let _ = self.push_toast(
                    ToastRequest::new(
                        ToastKind::Info,
                        "Active session has stopped — switch to a live agent session to run the daily audit",
                    ),
                    cx,
                );
                return false;
            }
            DailyAuditNudgePlan::RejectPlainShell => {
                let _ = self.push_toast(
                    ToastRequest::new(
                        ToastKind::Info,
                        "Active session is a plain shell — start a coding agent first to run the daily audit",
                    ),
                    cx,
                );
                return false;
            }
            DailyAuditNudgePlan::PasteOnlyBusy | DailyAuditNudgePlan::PasteAndSubmit => {}
        }

        if self.in_flight_audit_nudges.contains(&active_session_id) {
            let _ = self.push_toast(
                ToastRequest::new(
                    ToastKind::Info,
                    "Daily audit nudge already submitting to active session",
                ),
                cx,
            );
            return false;
        }

        let prompt = build_daily_audit_nudge_prompt(
            &pill.repo_label,
            &pill.recommended_audit,
            pill.days_overdue,
        );
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Err(err) = self
            .runtime
            .send_paste_to_session(active_session_id, &prompt)
        {
            let _ = self.push_toast(
                ToastRequest::new(
                    ToastKind::Error,
                    format!("Failed to paste daily audit nudge: {err}"),
                ),
                cx,
            );
            return false;
        }

        self.center_terminal_pane.update(cx, |pane, _| {
            pane.snapshot_dirty = true;
            pane.selection.clear();
        });
        if let Some(window) = window {
            self.focus_center_terminal(window, cx);
        }
        self.reschedule_deadline_timer_if_sooner(cx);

        if action == DailyAuditNudgePlan::PasteOnlyBusy {
            let _ = self.push_toast(
                ToastRequest::new(
                    ToastKind::Info,
                    "Audit nudge pasted (session busy — press Enter when ready)",
                ),
                cx,
            );
            self.schedule_post_nudge_daily_audit_reprobe(cx);
            cx.notify();
            return true;
        }

        self.in_flight_audit_nudges.insert(active_session_id);
        let recommended_audit = pill.recommended_audit.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(COORDINATED_DISPATCH_SUBMIT_DELAY)
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.in_flight_audit_nudges.remove(&active_session_id);
                if shell
                    .runtime
                    .controller()
                    .session(active_session_id)
                    .is_none()
                {
                    return;
                }
                shell.runtime.set_timestamp_ms(shell.elapsed_ms());
                match shell.runtime.send_raw_input(active_session_id, b"\r") {
                    Ok(()) => {
                        shell.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
                        let _ = shell.push_toast(
                            ToastRequest::new(
                                ToastKind::Success,
                                format!("Nudged active session to run {recommended_audit}"),
                            ),
                            cx,
                        );
                        shell.schedule_post_nudge_daily_audit_reprobe(cx);
                        shell.reschedule_deadline_timer_if_sooner(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        let _ = shell.push_toast(
                            ToastRequest::new(
                                ToastKind::Error,
                                format!("Failed to submit daily audit nudge: {err}"),
                            ),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use owo_mux_core::{
        CenterStageView, MuxBuiltInSurface, OwOUiSurface, OwOUiWebViewTarget, SessionId,
        StatusBarTone,
    };

    use super::{NonTerminalStatusBarInput, project_non_terminal_status_bar};

    #[test]
    fn non_terminal_status_bar_returns_none_for_terminal_and_projects_manage_settings_kanban_and_artifact()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            project_non_terminal_status_bar(&NonTerminalStatusBarInput {
                center_view: &CenterStageView::Terminal,
                active_browser_url: None,
                workspace_count: 3,
                session_count: 5,
                theme_label: "OwO Brass",
                active_host_label: Some("Local"),
                tickets_repo: Some("OwO-Workshop/owo-mux"),
                tickets_has_error: false,
                ambient_preset_label: "Harmonic Ribbons",
            }),
            None
        );

        let manage = project_non_terminal_status_bar(&NonTerminalStatusBarInput {
            center_view: &CenterStageView::BuiltInWebViewSession {
                session_id: SessionId::new(1),
                surface: MuxBuiltInSurface::SessionTracker,
            },
            active_browser_url: None,
            workspace_count: 3,
            session_count: 5,
            theme_label: "OwO Brass",
            active_host_label: Some("Local"),
            tickets_repo: None,
            tickets_has_error: false,
            ambient_preset_label: "Harmonic Ribbons",
        })
        .ok_or("expected manage status bar view")?;
        assert_eq!(
            manage.folder_name.as_deref(),
            Some("owo-mux://manage · 3 workspaces")
        );
        assert!(manage.segments.is_empty());
        let manage_health = manage.system_pill.ok_or("expected manage health pill")?;
        assert!(manage_health.metrics.is_empty());
        assert_eq!(manage_health.label, "config synced · built-in");
        assert_eq!(manage_health.tone, StatusBarTone::Green);

        let settings = project_non_terminal_status_bar(&NonTerminalStatusBarInput {
            center_view: &CenterStageView::WebViewSession {
                session_id: SessionId::new(2),
                target: OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?,
            },
            active_browser_url: None,
            workspace_count: 0,
            session_count: 4,
            theme_label: "OwO Brass",
            active_host_label: Some("Local"),
            tickets_repo: None,
            tickets_has_error: false,
            ambient_preset_label: "Harmonic Ribbons",
        })
        .ok_or("expected settings status bar view")?;
        assert_eq!(settings.folder_name.as_deref(), Some("owo-ui://mux"));
        let settings_health = settings
            .system_pill
            .ok_or("expected settings health pill")?;
        assert!(settings_health.metrics.is_empty());
        assert_eq!(settings_health.label, "OwO Brass · Embedded");

        let dev_browser = project_non_terminal_status_bar(&NonTerminalStatusBarInput {
            center_view: &CenterStageView::WebViewSession {
                session_id: SessionId::new(3),
                target: OwOUiWebViewTarget::new(OwOUiSurface::Engine, None)?,
            },
            active_browser_url: Some("http://localhost:4173/"),
            workspace_count: 0,
            session_count: 4,
            theme_label: "OwO Brass",
            active_host_label: Some("Local"),
            tickets_repo: None,
            tickets_has_error: false,
            ambient_preset_label: "Harmonic Ribbons",
        })
        .ok_or("expected web browser status bar view")?;
        assert_eq!(
            dev_browser.folder_name.as_deref(),
            Some("http://localhost:4173")
        );
        let browser_health = dev_browser
            .system_pill
            .ok_or("expected browser health pill")?;
        assert_eq!(browser_health.label, "browser.* ready · Embedded");

        let kanban_err = project_non_terminal_status_bar(&NonTerminalStatusBarInput {
            center_view: &CenterStageView::BuiltInWebViewSession {
                session_id: SessionId::new(4),
                surface: MuxBuiltInSurface::Kanban,
            },
            active_browser_url: None,
            workspace_count: 0,
            session_count: 4,
            theme_label: "OwO Brass",
            active_host_label: Some("Local"),
            tickets_repo: Some("OwO-Workshop/owo-mux"),
            tickets_has_error: true,
            ambient_preset_label: "Harmonic Ribbons",
        })
        .ok_or("expected kanban status bar view")?;
        assert_eq!(
            kanban_err.folder_name.as_deref(),
            Some("owo-mux://kanban · OwO-Workshop/owo-mux")
        );
        let kanban_health = kanban_err
            .system_pill
            .ok_or("expected kanban health pill")?;
        assert_eq!(kanban_health.label, "sync error · built-in");
        assert_eq!(kanban_health.tone, StatusBarTone::Red);

        let artifact = project_non_terminal_status_bar(&NonTerminalStatusBarInput {
            center_view: &CenterStageView::Artifact {
                path: PathBuf::from("/tmp/report.html"),
                title: "Report".into(),
            },
            active_browser_url: None,
            workspace_count: 0,
            session_count: 4,
            theme_label: "OwO Brass",
            active_host_label: Some("Local"),
            tickets_repo: None,
            tickets_has_error: false,
            ambient_preset_label: "Harmonic Ribbons",
        })
        .ok_or("expected artifact status bar view")?;
        assert_eq!(
            artifact.folder_name.as_deref(),
            Some("owo-artifact://report.html")
        );
        let artifact_health = artifact
            .system_pill
            .ok_or("expected artifact health pill")?;
        assert_eq!(artifact_health.label, "local artifact · read-only");
        assert_eq!(artifact_health.tone, StatusBarTone::Dim);
        Ok(())
    }
}
