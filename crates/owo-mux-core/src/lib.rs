//! Pure-Rust domain model, state machine, and port traits for OwO Mux.

mod agent_detect;
mod agent_shim;
mod agents;
mod ambient;
mod artifact_discovery;
mod artifacts;
mod assets;
mod blake3;
mod bridges;
mod buddies;
mod context_drawer;
mod control;
mod controller;
mod coupled_driver;
mod daily_audit;
mod debug_perf;
mod domain;
mod ecosystem_state;
mod error;
mod file_logger;
mod ghostty_config;
mod host_config;
mod icon_packs;
mod input;
mod json;
mod markdown_copy;
mod mcp_policy;
mod mux_apps;
mod notifications;
mod owo_ui;
mod palette;
mod peer_auth;
mod power;
mod presets;
mod prompt_edit;
mod runtime;
mod selection;
mod session_backend;
mod session_history;
mod session_persistence;
mod settings;
mod simd;
mod state_detector;
mod suites;
mod system_metrics;
mod telemetry;
mod terminal;
mod terminal_bridge;
mod terminal_settings;
mod theme;
mod tickets;
mod tmux_control;
mod viewport_observer;

pub use agent_detect::{
    AGENT_BUDDY_FRAME_COUNT, BIG_FIVE_HARNESSES, CommandClassification, DetectedAgentKind,
    FileDropQuoting, HarnessProfile, HarnessScrollBehavior, INTERACTIVE_SHELL_COMMANDS,
    SessionAgentDetector, classify_foreground_command, classify_title, is_idle_shell_command,
};
pub use agent_shim::{
    enable_status_line_in_settings_file, find_real_agent_binary, insert_status_line_into_settings,
    resolve_harness_status_line_script,
};
pub use agents::{
    AgentProfile, AgentRegistry, BASE_SCRUBBED_PARENT_ENV_VARS, BUILTIN_AGENT_IDS,
    CLAUDE_LIFECYCLE_HOOK_EVENTS, DEFAULT_AGENT_FALLBACK, GROK_STATUS_LINE_CONFIG_OVERLAY,
    PROMPT_PLACEHOLDER, StatusLineHook, format_uuid_v4, grok_status_line_config_overlay,
    is_valid_agent_id, is_valid_env_var_name, resolve_default_agent,
};
pub use ambient::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_INTERVAL_MS, AMBIENT_FRAME_WIDTH, AMBIENT_PHASE_SPEED,
    AMBIENT_SCHEMA_VERSION, AMBIENT_TARGET_FPS, AmbientCategory, AmbientPersistenceError,
    AmbientPreset, AmbientSliverState, DEFAULT_AMBIENT_STATE_RELATIVE_PATH,
    LEGACY_AMBIENT_STATE_RELATIVE_PATH, MAX_AMBIENT_HEIGHT, MAX_AMBIENT_WIDTH,
    VectorAmbientPreset, default_ambient_state_path, fast_sin, load_ambient_state,
    parse_ambient_state,
    render_ambient_frame, render_ambient_frame_bgra, render_ambient_frame_scalar_reference,
    render_ambient_nv12_planes, render_ambient_pixel, render_custom_ambient_frame,
    render_custom_ambient_frame_bgra, render_custom_ambient_nv12_planes,
    render_custom_ambient_pixel, save_ambient_state_atomic, serialize_ambient_state,
};
pub use artifact_discovery::{
    ArtifactStreamScanner, DiscoveredArtifact, DiscoveredArtifactKind, DiscoveredArtifactSource,
    DiscoveredArtifactTarget, MAX_ARTIFACTS_PER_SESSION, MAX_SAFE_ARTIFACT_FILENAME_CHARS,
    RawArtifactCandidate, file_url_to_html_path, file_url_to_renderable_path,
    is_degenerate_artifact_title, is_html_artifact_file, is_renderable_artifact_path_candidate,
    line_may_contain_artifact, normalize_home_env_prefix, normalize_html_artifact_path,
    normalize_renderable_artifact_path, resolve_relative_artifact_path, safe_artifact_filename,
};
pub use artifacts::{
    ArtifactError, ArtifactKind, ArtifactOpenRoute, ArtifactResolver, DEFAULT_ENTRY_FILENAME,
    DirectoryFingerprint, RENDERABLE_FILE_EXTENSIONS, RenderableFileCategory, ResolvedArtifact,
    ResolvedAsset, WebViewBounds, artifact_file_modified_epoch_secs, classify_renderable_extension,
    compute_artifact_fingerprint, encode_url_path_segments, expand_tilde_path,
    expand_tilde_path_with_home, format_artifacts_last_updated_label, is_allowed_navigation_url,
    is_renderable_artifact_file, is_renderable_file_extension, mime_type_for_path,
};
pub use assets::{
    ASSET_SCHEMA_VERSION, ActiveAssetSelections, AmbientEventKind, AmbientGradientStop,
    AmbientLayerKind, AmbientLayerSpec, AmbientParticleGroupSpec, AmbientParticleMotion,
    AmbientPeriodicEventSpec, AssetCategory, AssetError, AssetFileChange, AssetRegistry,
    CustomAmbientSpec, CustomBuddyAsset, CustomBuddyFrameData, CustomBuddyFrameInput,
    CustomBuddyState, CustomPaletteAsset, DEFAULT_ASSETS_DIR_RELATIVE_PATH,
    LEGACY_ASSETS_DIR_RELATIVE_PATH, LOCAL_PACK_BUDDY_PREFIX, LocalBuddyPackAsset,
    LocalBuddyPackCharacterAsset, MAX_AMBIENT_GRADIENT_STOPS, MAX_AMBIENT_JSON_BYTES,
    MAX_AMBIENT_PARTICLE_GROUPS, MAX_AMBIENT_PARTICLES_PER_GROUP, MAX_AMBIENT_PERIODIC_EVENTS,
    MAX_AMBIENT_WAVE_LAYERS, MAX_ASSET_DESCRIPTION_CHARS, MAX_ASSET_ID_LEN, MAX_ASSET_LABEL_CHARS,
    MAX_ASSETS_PER_CATEGORY, MAX_BUDDY_FRAME_FILE_BYTES, MAX_BUDDY_FRAMES_PER_STATE,
    MAX_BUDDY_MANIFEST_JSON_BYTES, MAX_CHARACTERS_PER_PACK, MAX_LOCAL_BUDDY_PACKS,
    MAX_PACK_FRAMES_PER_POSE, MAX_PACK_MANIFEST_JSON_BYTES, MAX_PACK_STRIP_DIM,
    MAX_PACK_STRIP_PNG_BYTES, MAX_PALETTE_JSON_BYTES, MAX_PIXEL_GRID_DIM,
    MAX_SELECTIONS_JSON_BYTES, apply_chroma_key_rgba, default_assets_dir, default_label_from_slug,
    local_pack_character_id, parse_local_pack_character_id, resolve_asset_label,
    slice_strip_pose_frames, validate_asset_id, validate_buddy_selection_id,
    validate_custom_ambient_id, validate_custom_palette_id,
};
pub use blake3::blake3_hex;
pub use suites::{
    MAX_SUITE_LABEL_LEN, MAX_SUITE_SESSIONS, MAX_SUITE_WORKSPACE_LEN, OWO_QUICK_OPEN_TOOLS,
    OpenSuiteOutcome, OwoQuickOpenTool, OwoSuitesConfig, SuiteDefinition, SuiteSessionSlug,
    builtin_suites, is_valid_suite_slug, load_suites_config_from_config_dir,
    load_suites_config_from_path, parse_suites_config_toml, validate_suite_name,
    validate_suite_workspace,
};
#[cfg(any(test, feature = "sim"))]
pub use bridges::SimSpeakBridge;
pub use bridges::{
    AddonHandoffAction, AddonLifecycleAction, AddonLifecycleCommand, BridgesConfig,
    CANONICAL_SPEAK_INDEX_RELATIVE_PATH, CANONICAL_SPEAK_SOCKET_RELATIVE_PATH,
    CANONICAL_SPEAK_SUPPORT_RELATIVE_PATH, DEFAULT_SPEAK_LIST_LIMIT, MAX_SPEAK_LIST_LIMIT,
    MAX_SPEAK_RESPONSE_BYTES, MAX_SPEAK_SNIPPETS, MAX_SPEAK_TRANSCRIPT_ID_CHARS,
    OWO_SPEAK_APP_BUNDLE_NAME, OwOAddonId, RightDrawerVisibility, SPEAK_ACTIVE_FINGERPRINT_POLL_MS,
    SPEAK_ACTIVE_FULL_POLL_MS, SPEAK_BG_FULL_POLL_MS, SPEAK_BG_PROBE_INTERVAL_MS,
    SPEAK_CONFIG_RELATIVE_PATH, SPEAK_SNIPPETS_CONFIG_RELATIVE_PATH, SPEAK_SOCKET_IO_TIMEOUT_MS,
    SpeakBridgeError, SpeakBridgePort, SpeakEventKind, SpeakEventUpdate, SpeakFileStamp,
    SpeakLiveEventState, SpeakRefreshDecision, SpeakSnippet, SpeakSpeaker, SpeakStatus,
    SpeakStoreFingerprint, SpeakTabMode, SpeakTranscriptDetail, SpeakTranscriptMode,
    SpeakTranscriptPage, SpeakTranscriptSegment, SpeakTranscriptSummary, UnixSpeakBridgeClient,
    check_speak_peer_euid, default_speak_socket_candidates, detect_owo_control_installed,
    detect_owo_control_installed_in, detect_owo_speak_installed, detect_owo_speak_installed_in,
    evaluate_speak_refresh_tick, evaluate_speak_refresh_tick_with_owod, format_speak_duration,
    format_speak_timestamp_ms, is_macos_app_installed, probe_speak_store_fingerprint,
    resolve_addon_handoff, resolve_addon_lifecycle_command, resolve_speak_socket_candidates,
    resolve_speak_tab_enabled, sanitize_speak_terminal_insert_text, should_probe_speak_bridge,
    show_addons_plus_button, speak_next_deadline_ms, speak_next_deadline_ms_with_owod,
    validate_speak_transcript_id, visible_right_drawer_tabs,
};
pub use buddies::{
    ALARMED_FRAME_DURATION_MS, BUDDY_ANIMATION_FRAME_COUNT, BUDDY_SPRITE_GRID_SIZE, BuddyError,
    BuddyPose, BuddySpriteOverride, BuddyStateController, BuddyViewState, CustomBuddyCharacter,
    CustomSpriteGrid, EASTER_EGG_MAX_CLICK_GAP_MS, EASTER_EGG_REQUIRED_CLICKS,
    EasterEggClickOutcome, EasterEggClickTracker, LocalBuddyPack, MAX_BUDDY_NOTE_DISPLAY_CHARS,
    MAX_CUSTOM_NOTE_CHARS, MAX_CUSTOM_SPRITE_DIM, MAX_PILL_LABEL_CHARS, SNOOZING_FRAME_DURATION_MS,
    TYPING_FRAME_DURATION_MS, WAVING_FRAME_DURATION_MS, compact_pill_label, frame_index_at,
    frame_index_for_icon_at, frame_index_for_icon_session, frame_index_for_session,
    parse_species_name, pose_for_status,
};
pub use context_drawer::{
    ContextDrawerTileInputs, ContextDrawerWasmPluginSummary, ContextPluginId, ContextPluginKind,
    ContextPluginStatusDot, ContextPluginTile, build_context_plugin_tiles,
    context_tile_grid_columns, context_tile_row_ranges, resolve_active_context_plugin,
};
#[cfg(any(test, feature = "sim"))]
pub use control::SimControlServer;
pub use control::{
    ActivePtyPidSnapshot, ArtifactStateSnapshot, AttentionColorUpdate, BuddySpriteCommand,
    CANONICAL_DIRECT_SOCKET_DISPLAY, CapabilityTier, CockpitStateSnapshot, ControlCommand,
    ControlError, ControlPeerOrigin, ControlServer, CycleDirection,
    DEFAULT_CONTROL_SOCKET_RELATIVE_PATH, DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
    DispatchLauncherSnapshot, DrawerSectionTarget, FocusTarget, HealthReport, HealthStatus,
    HostConnectionStatus, JSONRPC_CAPABILITY_DENIED, JSONRPC_EXECUTION_ERROR,
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, LayoutPreset, MAX_CONTROL_MESSAGE_BYTES,
    MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS, MAX_PROCESS_ANCESTRY_DEPTH, MAX_PTY_STREAM_FRAME_BYTES,
    MAX_READ_TERMINAL_OFFSET, MAX_READ_TERMINAL_SCROLLBACK_LINES, MAX_SEND_KEY_EVENTS,
    MAX_SEND_KEYS_BYTES, MAX_UNIX_SOCKET_PATH_BYTES, MAX_WASM_PANEL_ID_LEN, MCP_PROTOCOL_VERSION,
    MCP_SERVER_NAME, MCP_TOOL_PREFIX, MUX_ABILITY_CAPABILITIES, McpConfig, McpPolicy, McpServer,
    NotificationSettingsUpdate, OWO_CTL_MIN_PROTOCOL_SEMVER, OWO_CTL_PROTOCOL_SEMVER,
    PtyStreamAttachRequest, PtyStreamFrame, PtyStreamMode, RegisteredWasmPanel, SampleArtifactKind,
    ScreenshotWindow, SettingsStateSnapshot, SpeakTabTarget, StageRectSnapshot,
    StatusBarSettingsUpdate, TerminalOutputFormat, TerminalRoleTarget, TicketsStateSnapshot,
    ToastActionRequest, UiHeartbeat, UiNavigationTarget, UiStateSnapshot, WindowsStateSnapshot,
    apply_buddy_note_command, apply_buddy_sprite_command, apply_layout_to_runtime,
    artifact_kind_wire_name, authorize_command_for_peer, authorize_command_for_peer_with_target,
    build_ability_manifest_json, build_recent_logs_payload, build_service_describe_result,
    built_in_surface_session_ids, canonical_mcp_tool_name, classify_peer_origin,
    classify_peer_origin_with_session, classify_peer_origin_with_tty, current_epoch_ms,
    decode_control_health_response, decode_control_socket_response,
    default_app_control_socket_path, detect_layout_preset, encode_control_ctl_request,
    encode_control_health_request, encode_control_pty_stream_attach_request,
    encode_control_socket_request, encode_control_watch_stage_request, evaluate_ui_heartbeat,
    execute_get_session_status, execute_list_sessions, execute_read_terminal,
    execute_reorder_sidebar_items, execute_send_keys, execute_set_theme,
    handle_control_socket_line, handle_control_socket_line_with_approvals,
    handle_control_socket_line_with_approvals_and_targets, handle_control_socket_line_with_health,
    handle_control_socket_line_with_health_and_origin,
    handle_control_socket_line_with_health_origin_and_session, is_built_in_surface_active,
    jsonrpc_error_line, mux_settings_session_ids, mux_settings_ui_state,
    open_artifact_in_browser_response, open_suite_response, open_ui_surface_response,
    parse_ambient_or_custom_arg,
    parse_ambient_preset_arg, parse_attention_color_spec, parse_control_pty_stream_attach_request,
    parse_control_watch_stage_request, parse_default_sidebar_mode_arg, parse_mcp_config,
    parse_one_based_index_str, parse_panel_slot, parse_pty_stream_frame,
    parse_right_drawer_tab_arg, parse_session_id_str, parse_session_indicator,
    parse_session_status, parse_sidebar_mode_arg, parse_terminal_font_size_f64,
    parse_terminal_key_name, parse_terminal_settings_update_strict,
    parse_theme_or_custom_palette_arg, parse_ticket_filter, parse_ticket_state,
    parse_toast_action_arg, parse_toast_auto_dismiss_secs_f64, plan_mux_settings_open,
    resolve_and_parse_ghostty_import, resolve_target_session_id, serialize_agent_profiles_payload,
    serialize_ambients_list_payload, serialize_artifact_state_payload, serialize_attention_result,
    serialize_buddy_sprites_list_payload, serialize_close_result, serialize_cockpit_state,
    serialize_configured_apps_payload, serialize_cycle_result, serialize_debug_hud_toggle_payload,
    serialize_dismiss_toasts_payload, serialize_dispatch_launcher_payload,
    serialize_dispatch_result, serialize_folder_payload, serialize_ghostty_import_payload,
    serialize_keep_alive_payload, serialize_launch_configured_app_payload,
    serialize_launch_preset_payload, serialize_layout_payload, serialize_navigate_ui_payload,
    serialize_palettes_list_payload, serialize_panels_payload, serialize_presets_list_payload,
    serialize_save_preset_payload, serialize_send_toast_payload, serialize_session_payload,
    serialize_settings_state_payload, serialize_terminal_themes_payload, serialize_tickets_payload,
    serialize_tickets_state_payload, serialize_ui_state_payload, serialize_windows_state_payload,
    session_id_to_json, strip_mcp_tool_prefix, tool_tier_by_name, validate_unix_socket_path,
    validate_wasm_panel_id,
};
pub use controller::{CockpitController, ExternalAppReleaseOutcome};
pub use coupled_driver::{
    CoupledDriverContext, CoupledDriverSpawnSpec, CoupledSurfaceKind, OWO_COUPLED_SESSION_ID_ENV,
    OWO_COUPLED_SURFACE_ENV, OWO_COUPLED_URL_ENV, OWO_MUX_CONTROL_SOCK_ENV,
    build_coupled_driver_context_prompt, build_coupled_driver_spawn_spec,
    resolve_coupled_driver_workspace,
};
pub use daily_audit::{
    AuditLogReadOutcome, AuditUrgency, DAILY_AUDIT_OVERDUE_THRESHOLD_DAYS,
    DAILY_AUDIT_REFRESH_INTERVAL_MS, DAILY_AUDIT_STRATEGIES, DailyAuditStatus,
    MAX_AUDIT_LOG_FILE_BYTES, RemoteDailyAuditProbe, StatusBarAuditPill, audit_log_candidate_paths,
    audit_log_candidate_slugs, build_daily_audit_nudge_prompt, build_remote_daily_audit_script,
    build_remote_daily_audit_script_for_cwd, civil_date_to_days_since_epoch,
    classify_audit_urgency, days_since_epoch_to_civil_date, format_iso_ymd, is_valid_audit_slug,
    is_valid_civil_date, parse_daily_audit_log, parse_iso_ymd, parse_remote_daily_audit_output,
    project_status_bar_audit_pill, read_local_audit_log_from_env, resolve_audit_log_path,
    sanitize_audit_slug,
};
pub use debug_perf::{
    DEBUG_FRAME_RING_CAPACITY, DEBUG_HUD_BAR_COUNT, DEBUG_HUD_REFRESH_INTERVAL_MS,
    DEBUG_MODE_REQUIRED_ERROR, DebugBenchmarkMetric, DebugBenchmarkSuiteReport, DebugHudSnapshot,
    ECHO_LATENCY_MAX_SAMPLE, ECHO_LATENCY_RING_CAPACITY, EchoLatencyEstimator, EchoLatencySummary,
    FRAME_TIME_GOOD_MAX_MS, FRAME_TIME_GRAPH_CEILING_MS, FRAME_TIME_WARN_MAX_MS, FrameTimeTier,
    FrameTimingBar, FrameTimingRingBuffer, FrameTimingSummary, PtyThroughputTracker,
    debug_hud_next_deadline_ms, frame_time_tier, is_echo_probe_input, run_debug_benchmark_suite,
};
pub use domain::{
    Artifact, ArtifactId, ArtifactTarget, Buddy, BuddyId, BuddySpecies,
    CONTEXT_USAGE_HIGH_THRESHOLD_PERCENT, CONTEXT_USAGE_MODERATE_THRESHOLD_PERCENT,
    ContextUsageLevel, ExternalAppTarget, Host, HostId, HostKind, KeepAliveState,
    MAX_EXTERNAL_APP_IDENTIFIER_CHARS, MAX_EXTERNAL_APP_SUBTITLE_CHARS, MAX_FOLDER_NAME_CHARS,
    MAX_SHARE_PEER_LABEL_CHARS, Panel, PanelId, PanelSlot, RightDrawerTab, Session, SessionFolder,
    SessionId, SessionIndicator, SessionShareMode, SessionStatus, SessionTelemetry, Ticket,
    TicketId, TicketState, validate_external_app_bundle_id, validate_external_app_name,
    validate_external_app_subtitle, validate_external_app_window_key,
};
pub use ecosystem_state::{
    ActiveWorkspaceMetadata, EcosystemServiceState, EcosystemStateCache, EcosystemStateDelta,
    EcosystemStateEntry, EcosystemStatusBadge, MAX_STATE_PUBLISH_PAYLOAD_BYTES,
    MUX_STATE_TABLE_KEY, MuxLiveStateSnapshot, format_service_display_label,
    project_mux_live_state, project_mux_live_state_with_context, summary_state_color_hex,
    summary_state_priority,
};
pub use error::CoreError;
pub use file_logger::{
    DEFAULT_LOG_MAX_BYTES, DEFAULT_MAX_FILE_MB, DEFAULT_MAX_ROTATED_FILES, InputDebugEvent,
    InputKeyKind, LOG_PATH_ENV_VAR, LOG_STDERR_ENV_VAR, LogContext, LogLevel, LoggerConfig,
    MUX_LOG_SERVICE_ID, MuxLogSink, OwoLogger, RECENT_LOG_CAPACITY, REDACTED,
    REPEAT_SUPPRESS_WINDOW, current_log_level, current_log_path, default_log_path, error_count,
    format_utc_timestamp, init_default_file_logger, init_mux_logger,
    is_input_debug_logging_enabled, is_log_level_enabled, log_event, log_input_debug,
    log_session_error, log_structured, parse_log_level, recent_log_lines, redact_fields,
    resolve_log_dir_from, resolve_log_path_from, set_log_level,
};
pub use ghostty_config::{
    DEFAULT_GHOSTTY_MACOS_RELATIVE_PATH, DEFAULT_GHOSTTY_XDG_RELATIVE_PATH, GhosttyConfigError,
    GhosttyConfigSnapshot, GhosttyImportReport, MAX_GHOSTTY_CONFIG_BYTES, MAX_INCLUDE_DEPTH,
    MAX_INCLUDED_FILES, default_ghostty_config_paths, discover_default_ghostty_config_path,
    find_active_ghostty_config_path, load_ghostty_config_file, load_ghostty_config_snapshot,
    parse_ghostty_config,
};
pub use host_config::{
    DEFAULT_CONTROL_PERSIST_SECS, DEFAULT_LOCAL_HOST_ID, DEFAULT_LOCAL_HOST_LABEL,
    DEFAULT_LOCAL_TMUX_SESSION, DEFAULT_LOCAL_TMUX_SOCKET, DEFAULT_SERVER_ALIVE_COUNT_MAX,
    DEFAULT_SERVER_ALIVE_INTERVAL_SECS, DEFAULT_SSH_CONNECT_TIMEOUT_SECS,
    DEFAULT_TMUX_SESSION_NAME, HostConfigError, LocalHostConfig, MAX_CONTROL_PATH_BYTES,
    MAX_OWO_SHARED_CONFIG_BYTES, MUX_CONFIG_FILE_NAME, OWO_SHARED_CONFIG_FILE_NAME,
    OwoLoggingConfig, OwoMuxConfig, OwoSharedDefaultsConfig, REMOTE_HOMEBREW_PATH_PREFIX,
    RemoteHostConfig,
    add_remote_host_to_config_path, add_remote_host_to_config_path_with_hash,
    add_remote_host_to_config_path_with_hook, add_remote_host_to_config_path_with_legacy,
    add_remote_host_to_toml, build_remote_tmux_command, build_ssh_control_args,
    build_ssh_multiplexed_command_args, command_control_socket_path_checked,
    default_control_socket_path, default_control_socket_path_checked, default_owo_config_dir,
    default_owo_shared_config_path, is_valid_absolute_remote_dir,
    load_shared_defaults_config_from_config_dir, load_shared_defaults_config_from_path,
    load_shared_logging_config_from_config_dir, load_shared_logging_config_from_path,
    load_shared_theme_preset_from_path, load_theme_preset_from_config_dir,
    mux_config_path_for_home, parse_shared_defaults_config_toml, parse_shared_logging_config_toml,
    parse_shared_theme_preset_toml,
    prepare_ssh_control_socket_dir, read_config_file_blake3_bounded, read_default_config_file,
    remove_remote_host_from_config_path, remove_remote_host_from_config_path_with_hash,
    remove_remote_host_from_config_path_with_hook, remove_remote_host_from_config_path_with_legacy,
    remove_remote_host_from_toml, resolve_control_socket_path,
    resolve_logging_level_from_state_payload, resolve_owo_config_dir_from_env,
    resolve_owo_shared_config_path_from_env,
};
pub use icon_packs::{
    BuddyIconId, IconPackId, STANDARD_BUDDY_FRAME_COUNT, SessionIconContext, StandardBuddy,
};
pub use input::{
    CMD_O_DOUBLE_TAP_WINDOW_MS, ClickCursorContext, ClickCursorTrigger, CmdODoubleTapDetector,
    CmdODoubleTapOutcome, DropPathError, KITTY_FLAG_DISAMBIGUATE, KITTY_FLAG_REPORT_ALL_KEYS,
    KITTY_FLAG_REPORT_EVENTS, KITTY_FLAGS_MASK, KeyModifiers, MAX_ALT_SCROLL_STEPS,
    MAX_CLICK_CURSOR_ARROW_STEPS, TerminalKeyAction, TerminalKeyEvent, TerminalKeyInput,
    TerminalMouseAction, TerminalMouseButton, TerminalMouseEvent, TerminalMouseFormat,
    TerminalMouseSurface, TerminalMouseTrackingMode, encode_alt_scroll_bytes,
    encode_key_event_with_options, encode_key_input, encode_key_input_with_options,
    encode_mouse_event_pure, encode_paste_bytes, encode_primary_screen_cmd_shortcut,
    format_dropped_paths, format_shell_path, is_unsafe_paste, plan_click_to_cursor_bytes,
    shell_single_quote,
};
pub use json::{
    JsonValue, MAX_CUSTOM_SPRITE_RGBA_BYTES, MAX_JSON_DEPTH, decode_base64, encode_base64,
    parse_json,
};
pub use markdown_copy::{
    claude_transcript_markdown_for_selection, has_markdown_structure, render_to_markdown,
    selection_to_markdown,
};
pub use mcp_policy::{
    APPROVAL_TTL_MS, ApprovalDecision, ApprovalStatus, MAX_MCP_POLICY_BYTES, MAX_PENDING_APPROVALS,
    MCP_POLICY_FILENAME, McpApprovalQueue, McpPolicyDecision, McpPolicyFile, McpPolicyLoadOutcome,
    McpPolicyTier, ResolvedApproval, StagedApprovalAction, StagedApprovalCard,
    default_mcp_policy_path, is_valid_approval_id, load_default_mcp_policy,
    load_mcp_policy_from_path, parse_mcp_policy_toml,
};
pub use mux_apps::{
    ConfiguredMuxApp, MAX_MUX_APP_ARG_BYTES, MAX_MUX_APP_ARGS, MAX_MUX_APP_COMMAND_BYTES,
    MAX_MUX_APP_ID_LEN, MAX_MUX_APP_TITLE_CHARS, MAX_MUX_APPS_CONFIG_BYTES,
    default_mux_apps_config_path, find_matching_session_for_configured_app, is_app_bundle_path,
    load_configured_mux_apps_from_path, load_default_configured_mux_apps, parse_mux_apps_toml,
    resolve_launch_invocation, validate_mux_app_id,
};
#[cfg(any(test, feature = "sim"))]
pub use notifications::SimBellPlayer;
pub use notifications::{
    BellPlayer, MAX_TOAST_ACTION_LABEL_CHARS, MAX_TOAST_BODY_CHARS, MAX_TOAST_TITLE_CHARS,
    MAX_VISIBLE_TOASTS, TOAST_MS_PER_SECOND, Toast, ToastAction, ToastActionButton, ToastCenter,
    ToastClickOutcome, ToastId, ToastKind, ToastPushOutcome, ToastRequest,
    notification_category_enabled, resolve_toast_accent_color, serialize_toast_payload,
};
#[cfg(unix)]
pub use owo_ui::validate_owo_ui_socket_path_before_connect;
pub use owo_ui::{
    AmbientSnapshotInput, AmbientWebViewAction, BuiltInWebViewMessage, CenterStageView,
    CustomAmbientSummary, KanbanSnapshotInput, KanbanWebViewAction, MAX_BUILTIN_ACTION_NAME_BYTES,
    MAX_BUILTIN_WEBVIEW_IPC_BYTES, MuxBuiltInSurface, OWO_ARTIFACT_SCHEME, OWO_MUX_BUILT_IN_CSP,
    OWO_MUX_SCHEME, OWO_ROOM_MAX_HOST_BYTES, OWO_ROOM_MAX_ID_BYTES, OWO_ROOM_MAX_KEY_BYTES,
    OWO_ROOM_MAX_URL_BYTES, OWO_ROOM_SOCKET_RELATIVE_PATH, OWO_UI_MAX_POST_BODY_BYTES,
    OWO_UI_MAX_RESPONSE_BYTES, OWO_UI_SCHEME, OWO_UI_SOCKET_IO_TIMEOUT_MS,
    OWO_UI_SOCKET_RELATIVE_PATH, OWO_UI_SOCKET_SECURITY_CONTEXT, OWO_UI_SOCKET_UNAVAILABLE_CONTEXT,
    OWO_UI_STRICT_CSP, OWO_URL_SCHEME, OpenCenterTabList, OwOUiHttpResponse, OwOUiSurface,
    OwOUiWebViewTarget, OwoRoomJoinLink, RoomSecret, SessionTrackerSnapshotInput,
    SessionTrackerWebViewAction, SidebarMenuItem, SidebarMenuTarget, SystemMonitorHostSummary,
    SystemMonitorSnapshotInput, SystemMonitorWebViewAction, build_ambient_webview_snapshot,
    build_kanban_webview_snapshot, build_owo_artifact_uri, build_session_tracker_webview_snapshot,
    build_sidebar_app_menu_items, build_sidebar_menu_items, build_system_monitor_webview_snapshot,
    center_view_for_session, default_owo_room_socket_path, default_owo_room_socket_path_from,
    default_owo_ui_socket_path, default_owo_ui_socket_path_from, default_owo_ui_socket_path_with,
    encode_built_in_webview_update_script, fetch_owo_ui_unix_socket, format_owo_ui_http_request,
    is_owo_ui_socket_unavailable_error, parse_owo_artifact_request_path,
    parse_owo_mux_request_surface, parse_owo_room_join_url, parse_owo_ui_http_response,
    parse_owo_ui_request_target, render_built_in_surface_html, render_owo_ui_offline_fallback_html,
    resolve_owo_cli_binary, resolve_owo_cli_binary_in, resolve_scoped_artifact_file,
    validate_owo_ui_route_path,
};
pub use palette::{
    DEFAULT_MAX_PALETTE_RESULTS, FuzzyMatch, MAX_PALETTE_QUERY_CHARS,
    MAX_TERMINAL_SNAPSHOT_LINE_CHARS, MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION,
    MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS, PaletteActionKind, PaletteArtifactAction, PaletteCategory,
    PaletteInputState, PaletteItem, PaletteItemKind, PaletteKeyAction, PalettePrefixFilter,
    ParsedPaletteQuery, RankedPaletteItem, SessionTerminalTextSnapshot,
    build_attach_pane_palette_item, build_reopen_session_palette_item,
    build_terminal_text_palette_items, char_indices_to_byte_ranges,
    extract_terminal_snapshot_lines_from_raw, extract_terminal_snapshot_palette_lines, fuzzy_match,
    parse_palette_query, rank_palette_items,
};
pub use peer_auth::{
    AUDIT_TOKEN_EUID_INDEX, AUDIT_TOKEN_PID_INDEX, AuditToken, LAUNCHD_PID,
    LAUNCHD_SIGNING_IDENTIFIER, PeerCodeSigningIdentity, VerifiedPeerCredentials,
    validate_audit_token_fields, validate_launchd_server_peer, validate_peer_code_signing,
    validate_same_peer_uid,
};
#[cfg(target_os = "macos")]
pub use peer_auth::{inspect_peer_code_signing_by_audit_token, query_peer_audit_token_raw_fd};
#[cfg(unix)]
pub use peer_auth::{
    verify_peer_code_signing_raw_fd, verify_peer_credentials, verify_peer_credentials_raw_fd,
    verify_peer_uid, verify_peer_uid_raw_fd, verify_server_peer_credentials,
    verify_server_peer_credentials_raw_fd,
};
#[cfg(any(test, feature = "sim"))]
pub use power::SimPowerAssertion;
pub use power::{
    ClamshellBehavior, DEFAULT_KEEP_ALIVE_REASON, KeepAliveController, KeepAliveSummary,
    PowerAssertion, PowerAssertionHandle, PowerEnvironment, PowerSource,
    classify_clamshell_behavior, lid_safe_badge_label,
};
pub use presets::{
    DEFAULT_WORKSPACE_PRESET_HOST, DEFAULT_WORKSPACE_PRESETS_RELATIVE_DIR,
    MAX_WORKSPACE_PRESET_CWD_BYTES, MAX_WORKSPACE_PRESET_FILE_BYTES,
    MAX_WORKSPACE_PRESET_INCLUDE_DEPTH, MAX_WORKSPACE_PRESET_INCLUDES,
    MAX_WORKSPACE_PRESET_LABEL_CHARS, MAX_WORKSPACE_PRESET_SESSIONS, MAX_WORKSPACE_PRESET_SLUG_LEN,
    MAX_WORKSPACE_PRESET_TITLE_CHARS, WORKSPACE_PRESET_SCHEMA_VERSION, WorkspacePreset,
    WorkspacePresetError, WorkspacePresetLaunchPlan, WorkspacePresetSession,
    default_workspace_presets_dir, delete_workspace_preset, list_workspace_presets,
    load_workspace_preset, parse_workspace_preset_toml, plan_preset_launch,
    resolve_workspace_preset_sessions, resolve_workspace_preset_sessions_in_memory,
    save_workspace_preset, serialize_workspace_preset_toml, snapshot_workspace_preset,
    validate_workspace_preset_slug,
};
pub use prompt_edit::{PromptShellState, plan_shell_click_cursor_bytes};
pub use runtime::{
    CockpitRuntime, MAX_SESSION_TITLE_CHARS, PTY_STREAM_SUBSCRIBER_QUEUE_CAPACITY, PtyStreamEvent,
    PtyStreamHub, PtyStreamSubscription, PtyStreamWakeCallback, PumpOutcome,
    ShareModeChangedCallback, TerminalFactory, WORKING_DIRECTORY_POLL_INTERVAL_MS,
    auto_session_title_from_working_directory, auto_session_title_from_working_directory_with_home,
    is_generic_shell_title, resolve_created_session_title,
};
pub use selection::{
    AnchoredSelection, SmartCopyTarget, TerminalCellPoint, TerminalGridGeometry,
    TerminalLinkRowSpan, TerminalLinkSpan, TerminalSelection, TerminalSelectionMode,
    extract_logical_line_at, extract_openable_url_span_at, extract_selected_text,
    extract_smart_target_at, extract_word_at, hit_test_terminal_cell, is_safe_openable_url,
    logical_line_row_bounds, resolve_cmd_hover_link, resolve_smart_copy_target,
};
#[cfg(any(test, feature = "sim"))]
pub use session_backend::SimSessionBackend;
pub use session_backend::{
    OWO_MUX_SESSION_ID_ENV, SessionBackend, SessionMetadataSnapshot, SessionOutputEvent,
    SessionProcessLiveness, SessionSpawnConfig, compute_redraw_bounce_size,
};
pub use session_history::{
    DEFAULT_SESSION_HISTORY_RELATIVE_PATH, LEGACY_SESSION_HISTORY_RELATIVE_PATH,
    MAX_SESSION_HISTORY_ENTRIES, RankedSessionTrackerItem, SESSION_HISTORY_SCHEMA_VERSION,
    SessionHistory, SessionHistoryEntry, SessionHistoryError, SessionTrackerAction,
    SessionTrackerItem, SessionTrackerSection, UnattachedPaneItem,
    capture_closed_session_history_entry, default_session_history_path,
    format_history_entry_subtitle, format_relative_closed_age, format_unattached_pane_subtitle,
    load_session_history, parse_session_history, rank_session_tracker_items,
    resolve_session_tracker_action, save_session_history_atomic, serialize_session_history,
    tracker_item_live_session_id,
};
pub use session_persistence::{
    DEFAULT_SESSIONS_STATE_RELATIVE_PATH, LEGACY_SESSIONS_STATE_RELATIVE_PATH, MAX_FOLDER_ID_BYTES,
    MAX_PERSISTED_FOLDERS, MAX_PERSISTED_SESSIONS, MAX_SESSIONS_STATE_BYTES, PersistedSession,
    PersistedSessionsState, SESSIONS_SCHEMA_VERSION, SessionPersistenceError, SidebarMode,
    apply_restored_session_metadata, capture_persisted_sessions,
    capture_persisted_sessions_preserving_order, clear_dismissed_remote_pane,
    default_sessions_state_path, ensure_private_directory, ensure_private_directory_strict,
    is_remote_pane_dismissed, legacy_app_support_fallback_path, load_sessions_state,
    parse_sessions_state, persisted_adoption_target_index, record_dismissed_remote_pane,
    resolve_restored_working_directory, save_sessions_state_atomic, serialize_sessions_state,
    should_auto_adopt_discovered_remote_pane, take_matching_persisted_remote,
    write_text_file_atomic,
};
pub use settings::{
    AppSettings, DEFAULT_SETTINGS_RELATIVE_PATH, DEFAULT_TERMINAL_FONT_SIZE_PX,
    DEFAULT_TERMINAL_LINE_HEIGHT_PX, DEFAULT_TOAST_AUTO_DISMISS_SECS, DefaultSidebarMode,
    LEGACY_SETTINGS_RELATIVE_PATH, MAX_TERMINAL_FONT_SIZE_PX, MAX_TOAST_AUTO_DISMISS_SECS,
    MIN_TERMINAL_FONT_SIZE_PX, MIN_TOAST_AUTO_DISMISS_SECS, NotificationSettings,
    SETTINGS_SCHEMA_VERSION, SettingsPersistenceError, StatusBarSettings,
    TERMINAL_FONT_SIZE_STEP_PX, clamp_terminal_font_size_px, clamp_toast_auto_dismiss_secs,
    debug_overlay_next_deadline_ms, default_settings_path, load_app_settings,
    load_app_settings_or_default, load_app_settings_or_default_with_config_dir, parse_app_settings,
    save_app_settings_atomic, serialize_app_settings, step_terminal_font_size_px,
    step_toast_auto_dismiss_secs, terminal_line_height_for_font_size,
};
pub use state_detector::{
    FOCUS_IN_SEQUENCE, FOCUS_OUT_SEQUENCE, FOCUS_REDRAW_SUPPRESSION_MS, IDLE_PROMPT_ENTER_GRACE_MS,
    IDLE_PROMPT_SETTLE_MS, MAX_OSC8_HYPERLINK_BYTES, OSC_7501_CAPABILITY_RESPONSE,
    OUTPUT_ACTIVITY_WINDOW_MS, OUTPUT_BURST_THRESHOLD_BYTES, OscSignalScanner, POST_ENTER_GRACE_MS,
    SILENCE_DEBOUNCE_MS, SessionStateDetector,
};
pub use system_metrics::{
    AGY_TRANSCRIPT_TAIL_BYTES, AGY_USAGE_POLL_COOLDOWN_SECS, AgentContextSnapshot,
    AgentUsageMetrics, AgyQuotaPool, AgyQuotaPoolKind, AgyQuotaSnapshot, AgySessionContext,
    AgyUsageThrottleCache, CLAUDE_TELEMETRY_RELATIVE_DIR, ClaudeHookTelemetryState,
    CodexRateLimitWindow, CodexSessionTelemetry, CpuCoreTicks, CpuMetrics, CpuTicksSample,
    DEFAULT_TOP_MEMORY_PROCESS_LIMIT, LoadLevel, MAX_USAGE_CACHE_FILE_BYTES, MemoryMetrics,
    PaceMood, ProcessMemoryEntry, QuotaProvider, QuotaWindowState, RemoteMetricsProbeResult,
    RemoteUsageProbeResult, STATUS_BAR_USAGE_REFRESH_INTERVAL_MS,
    SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS, SYSTEM_MONITOR_POLL_INTERVAL_MS, StatusBarInput,
    StatusBarSegment, StatusBarSegmentKind, StatusBarSystemPill, StatusBarTone, StatusBarView,
    StorageVolume, SystemMetricsSnapshot, UsageCacheState, agy_context_window_for_model,
    build_remote_metrics_collection_script, build_remote_metrics_collection_script_with_agy,
    build_remote_metrics_collection_script_with_agy_mode, build_remote_usage_cache_script,
    build_remote_usage_cache_script_for_agent, build_remote_usage_cache_script_for_provider,
    build_remote_usage_cache_script_with_options, classify_load_level, classify_pace_mood,
    classify_status_bar_context_tone, classify_status_bar_pace_tone, classify_status_bar_plan_tone,
    claude_context_window_for_model, claude_telemetry_session_path,
    clear_claude_hook_telemetry_dir_in_home, collect_codex_ps_tree_pids, compute_cpu_metrics,
    extract_agy_conversation_id_from_argv, extract_agy_conversation_id_from_ps_tree,
    extract_claude_session_id_from_ps_tree, extract_codex_rollout_path_from_lsof,
    extract_codex_session_id_from_ps_tree, format_agy_model_label, format_bytes,
    format_compact_tokens, format_duration_compact, format_reset_countdown, format_status_bar_pace,
    grok_context_window_for_model, load_agy_agent_context_from_home_with_conversation,
    load_agy_session_context_for_conversation_from_home, load_agy_session_context_from_home,
    load_agy_session_context_from_home_with_conversation, load_claude_context_from_transcript_path,
    load_claude_hook_telemetry_from_home, load_claude_session_context_from_home,
    load_claude_transcript_tail_from_home, load_codex_session_telemetry_from_home,
    load_codex_session_telemetry_from_home_with_session,
    load_codex_session_telemetry_from_rollout_path, load_gemini_cli_session_context_from_home,
    load_grok_session_context_from_home, load_usage_cache_from_env, load_usage_cache_from_home,
    merge_session_telemetry_with_structured, normalize_plan_percent, pace_state_token_hex,
    parse_agy_transcript_context, parse_agy_usage_json, parse_agy_usage_pools_json,
    parse_claude_transcript_tail, parse_codex_rollout_tail, parse_collected_metrics_output,
    parse_collected_metrics_output_with_agy, parse_collected_usage_and_context_output,
    parse_collected_usage_output, parse_cpu_ticks, parse_df_storage, parse_gemini_cli_chat_usage,
    parse_grok_session_files, parse_linux_meminfo, parse_macos_memory, parse_macos_swap_usage,
    parse_owo_mux_session_id_env, parse_ps_memory_by_process, parse_rfc3339_utc_epoch,
    parse_top_cpu_usage, parse_usage_toml_section, parse_usage_tsv, project_status_bar,
    project_status_bar_folder_name, project_status_bar_for_agent, project_status_bar_with_context,
    project_status_bar_with_context_and_pool, quota_provider_for_agent,
    remove_claude_hook_telemetry_from_home, resolve_agy_conversation_id_from_map,
    resolve_agy_conversation_ids_from_map, resolve_owo_home_from_env,
    save_claude_hook_telemetry_to_home, select_agy_quota_pool_for_model,
    update_claude_hook_telemetry_in_home, usage_cache_candidate_paths,
    usage_cache_candidate_paths_with_env, usage_percent, usage_toml_cache_candidate_paths_with_env,
};
pub use telemetry::{
    FOOTER_TELEMETRY_TAIL_ROWS, FooterScanResult, TELEMETRY_POLL_INTERVAL_MS,
    is_builtin_statusline_keyword, merge_session_telemetry, parse_footer_telemetry,
    parse_footer_telemetry_and_agent, parse_footer_telemetry_and_agent_with_keywords,
    parse_footer_telemetry_with_keywords,
};
#[cfg(any(test, feature = "sim"))]
pub use terminal::SimTerminalBackend;
pub use terminal::{
    ABSENT_ROW_ID, CellGlyph, CellSemanticContent, DEFAULT_TERMINAL_BG, DEFAULT_TERMINAL_CURSOR,
    DEFAULT_TERMINAL_FG, MAX_OSC52_CLIPBOARD_BYTES, ProgramStatusEvent, ProgramStatusState,
    ShellIntegrationEvent, TerminalBackend, TerminalCell, TerminalCellStyle, TerminalCursor,
    TerminalEvent, TerminalPalette, TerminalProgressState, TerminalRgb, TerminalRowMeta,
    TerminalScroll, TerminalScrollback, TerminalScrollbackPoint, TerminalSize, TerminalSnapshot,
};
#[cfg(any(test, feature = "sim"))]
pub use terminal_bridge::SimTerminalBridge;
pub use terminal_bridge::{
    ActiveRunningPhase, DEFAULT_BRIDGE_DEBOUNCE_MS, DEFAULT_BRIDGE_RECONNECT_INITIAL_MS,
    DEFAULT_BRIDGE_RECONNECT_MAX_MS, DEFAULT_BRIDGE_SLEEP_AFTER_SECS, DecodedWireFrame,
    HAPPY_TRANSIENT_DURATION_MS, MAX_BRIDGE_DEBOUNCE_MS, MAX_BRIDGE_RECONNECT_INITIAL_MS,
    MAX_BRIDGE_RECONNECT_MAX_MS, MAX_BRIDGE_SLEEP_AFTER_SECS, MIN_BRIDGE_RECONNECT_INITIAL_MS,
    MIN_BRIDGE_SLEEP_AFTER_SECS, OWO_AVATAR_SUBTITLE_MAX_BYTES, OWO_CRC16_INITIAL_VALUE,
    OWO_CRC16_POLYNOMIAL, OWO_PROTOCOL_CRC_BYTES, OWO_PROTOCOL_FRAME_DELIMITER,
    OWO_PROTOCOL_HEADER_BYTES, OWO_PROTOCOL_MAX_COBS_BYTES, OWO_PROTOCOL_MAX_PAYLOAD_BYTES,
    OWO_PROTOCOL_MAX_PERCENT, OWO_PROTOCOL_MAX_RAW_FRAME_BYTES, OWO_PROTOCOL_MIN_RAW_FRAME_BYTES,
    OWO_PROTOCOL_VERSION_V1, OWO_TIMER_MAX_DURATION_MS, OWO_TOKEN_ALERT_HEX, OWO_TOKEN_HAPPY_HEX,
    OWO_TOKEN_IDLE_HEX, OWO_TOKEN_SLEEPING_HEX, OWO_TOKEN_THINKING_HEX, OWO_TOKEN_WORKING_HEX,
    OWO_USB_DEFAULT_BAUD_RATE, OWO_USB_ESPRESSIF_VENDOR_ID, OWO_USB_SILABS_CP2102N_VENDOR_ID,
    OwOAvatarState, OwOFoleyClip, OwORgbMode, OwoWireFrameType, SerialPortCandidate,
    TerminalBridgeConfig, TerminalBridgePort, TerminalBridgeProtocolError, TerminalBridgeSnapshot,
    TerminalBridgeUpdate, WireFrameStreamDecoder, advance_terminal_bridge_state,
    compute_crc16_ccitt_false, decode_canonical_cobs, derive_terminal_bridge_state,
    encode_avatar_set_frame, encode_canonical_cobs, encode_foley_play_frame, encode_hello_frame,
    encode_rgb_set_frame, encode_update_frames, pack_wire_frame, select_terminal_serial_ports,
    take_next_sequence, truncate_subtitle_utf8, unpack_wire_frame, validate_hello_response_frame,
};
pub use terminal_settings::{
    ANSI_PALETTE_LEN, DEFAULT_CELL_HEIGHT_ADJUST_PX, DEFAULT_CURSOR_OPACITY_PERCENT,
    DEFAULT_MINIMUM_CONTRAST_TENTHS, DEFAULT_MOUSE_SCROLL_MULTIPLIER,
    DEFAULT_SCROLLBACK_LIMIT_BYTES, DEFAULT_TERMINAL_FONT_FAMILY,
    DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT, DEFAULT_TERMINAL_PADDING_X_PX,
    DEFAULT_TERMINAL_PADDING_Y_PX, FULL_PALETTE_LEN, MAX_CELL_HEIGHT_ADJUST_PX,
    MAX_CURSOR_OPACITY_PERCENT, MAX_MINIMUM_CONTRAST_TENTHS, MAX_MOUSE_SCROLL_MULTIPLIER,
    MAX_SCROLLBACK_LIMIT_BYTES, MAX_TERMINAL_FONT_FAMILY_CHARS, MAX_TERMINAL_FONT_FEATURES,
    MAX_TERMINAL_LINE_HEIGHT_PERCENT, MAX_TERMINAL_PADDING_PX, MIN_CELL_HEIGHT_ADJUST_PX,
    MIN_CURSOR_OPACITY_PERCENT, MIN_MINIMUM_CONTRAST_TENTHS, MIN_MOUSE_SCROLL_MULTIPLIER,
    MIN_TERMINAL_LINE_HEIGHT_PERCENT, MIN_TERMINAL_PADDING_PX, SettingsTab,
    TerminalClipboardWritePolicy, TerminalCursorStyle, TerminalPalettePreset, TerminalPaletteSpec,
    TerminalSettings, TerminalSettingsUpdate, TerminalVtConfig, clamp_cell_height_adjust_px,
    clamp_cursor_opacity_percent, clamp_line_height_percent, clamp_minimum_contrast_tenths,
    clamp_mouse_scroll_multiplier, clamp_scrollback_limit_bytes, clamp_terminal_padding_px,
    is_rgb_light, is_valid_opentype_feature_tag, parse_font_feature_spec,
    parse_terminal_settings_json_map, parse_terminal_settings_update_json_map,
    resolve_effective_terminal_settings, sanitize_font_features, terminal_palette_preset_to_json,
    terminal_settings_to_json_map, validate_font_family,
};
pub use theme::{
    ThemeColors, ThemeOverrides, ThemePreset, format_hex_rgb_color, load_embedded_shared_themes,
    parse_hex_rgb_color, parse_shared_themes_json,
};
#[cfg(any(test, feature = "sim"))]
pub use tickets::SimTicketSource;
pub use tickets::{
    ActiveRepoResolution, CONFIG_RELATIVE_PATH, DEFAULT_DISPATCH_AGENT, DEFAULT_DISPATCH_HOST,
    DispatchPlan, DispatchRequest, FALLBACK_BRANCH_SLUG, GroupedTicket, GroupedTickets,
    KanbanBoardColumns, KanbanTicket, MAX_BRANCH_SLUG_LEN, NEEDS_INFO_LABEL, NEEDS_TRIAGE_LABEL,
    READY_FOR_AGENT_LABEL, READY_FOR_HUMAN_LABEL, RUNBOOK_TOTAL_STEPS, RelativeSyncAgeBucket,
    RepoSlug, RunbookPopoverStep, RunbookProgressPopoverView, RunbookStepProgress,
    RunbookStepStatus, StaleTicketsAutoRefreshInput, SubIssueProgress,
    TICKET_SPINNER_FRAME_DURATION_MS, TICKET_SPINNER_FRAMES, TICKET_SYNC_STALE_THRESHOLD_MS,
    TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS, TicketFilter, TicketFuture, TicketRecord,
    TicketSource, TicketStageTone, TicketStatusBarView, TicketSyncErrorKind, TicketSyncPhase,
    TicketsConfig, TicketsStatusBarInput, TicketsStatusBarView, TicketsStatusTone,
    WORKTREE_SETUP_HOOK_RELATIVE_PATH, agent_skip_permissions_flag, apply_skip_permissions_flag,
    build_agent_invocation, build_agent_invocation_with_options, build_ticket_dispatch_prompt,
    classify_ticket_sync_error, collect_unprobed_session_dirs, decode_working_directory_path,
    default_config_path, extract_fallback_blockers, extract_fallback_parent,
    format_compact_relative_age, format_relative_sync_age, format_ticket_relative_updated_at,
    group_tickets, is_ticket_sync_stale, is_tickets_drawer_visible, is_valid_agent_command,
    match_configured_repo_for_dir, merge_repo_ticket_records, merge_watched_repos,
    next_relative_age_boundary_ms, parse_github_remote_url, parse_iso8601_utc_epoch_secs,
    parse_runbook_rollout_checklist, parse_runbook_step_label, parse_tickets_config,
    plan_worktree_dispatch, plan_worktree_dispatch_with_registry,
    plan_worktree_dispatch_with_skip_permissions, project_kanban_columns,
    project_runbook_progress_popover, project_ticket_status_bar, project_tickets_status_bar,
    relative_sync_age_bucket, resolve_active_session_repo, resolve_open_blocker_numbers,
    should_auto_refresh_stale_tickets, should_auto_refresh_visible_tickets, slugify_issue_title,
    tickets_next_deadline_ms,
};
pub use tmux_control::{
    DEFAULT_FALLBACK_LOGIN_SHELL, DEFAULT_PAUSE_AFTER_SECS, TmuxCommandBlock, TmuxControlEvent,
    TmuxControlParser, TmuxFlowController, TmuxLayoutChange, TmuxPaneInfo, TmuxPaneModes,
    TmuxPassthroughUnwrapper, TmuxPauseRecovery, TmuxProtocolError, decode_tmux_octal_bytes,
    encode_bracket_paste_query, encode_capture_pane, encode_continue_pane, encode_detach_client,
    encode_kill_pane, encode_list_panes, encode_new_window, encode_new_window_with_env,
    encode_pane_modes_query, encode_refresh_client_pause_after, encode_refresh_client_size,
    encode_send_keys_hex, encode_set_remain_on_exit, parse_pane_list, parse_pane_modes,
    parse_pane_row, unwrap_tmux_passthrough_sequences, validate_pane_id, validate_window_id,
};
pub use viewport_observer::{ViewportActivity, ViewportObservation, ViewportObserver};
