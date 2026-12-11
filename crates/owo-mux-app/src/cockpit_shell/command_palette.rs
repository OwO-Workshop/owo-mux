use super::*;

/// Formats a Command Palette Session item's `(subtitle, keywords)` without emitting `"needs input"` text (`RULE-027`).
const MANAGE_ACTION_TITLE: &str = "Manage Workspaces & History";
const MANAGE_ACTION_KEYWORDS: &str =
    "manage workspaces history reopen attach tracker session recent closed tmux";

pub(super) fn format_command_palette_session_meta(
    host_id: &str,
    status: SessionStatus,
    cwd: Option<&str>,
) -> (String, String) {
    let mut subtitle_parts = Vec::with_capacity(3);
    subtitle_parts.push(host_id);
    if let Some(status_label) = crate::theme::session_status_label(status) {
        subtitle_parts.push(status_label);
    }
    if let Some(dir) = cwd {
        subtitle_parts.push(dir);
    }
    let subtitle = subtitle_parts.join(" · ");
    let keywords = match crate::theme::session_status_label(status) {
        Some(status_label) => format!("session {host_id} {status_label}"),
        None => format!("session {host_id} attention waiting"),
    };
    (subtitle, keywords)
}

/// Projects valid discovered HTML artifacts for the active Session into searchable `PaletteCategory::Artifact` rows (`RULE-027`).
pub(super) fn build_discovered_artifact_palette_items(
    items: &[DiscoveredArtifact],
    local_host_id: &HostId,
    start_priority: u32,
) -> Vec<PaletteItem> {
    filter_valid_artifacts(items)
        .into_iter()
        .enumerate()
        .map(|(idx, artifact)| {
            let subtitle = artifact_row_subtitle(artifact, local_host_id);
            let host_label = if artifact.is_remote_file || &artifact.host_id != local_host_id {
                artifact.host_id.as_str()
            } else {
                "local"
            };
            let target_keyword = match &artifact.target {
                DiscoveredArtifactTarget::FilePath(path) => path.as_str(),
                DiscoveredArtifactTarget::Url(url) => url.as_str(),
                DiscoveredArtifactTarget::RemotePull { host } => host.as_str(),
            };
            PaletteItem {
                id: format!(
                    "artifact:discovered:{}:{}",
                    artifact.session_id.raw(),
                    artifact.dedup_key
                ),
                category: PaletteCategory::Artifact,
                title: artifact.title.clone(),
                subtitle,
                keywords: format!("artifact html discovered {host_label} {target_keyword}"),
                shortcut: None,
                default_priority: start_priority
                    .saturating_add(u32::try_from(idx).unwrap_or(u32::MAX)),
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
                    session_id: artifact.session_id,
                    dedup_key: artifact.dedup_key.clone(),
                }),
            }
        })
        .collect()
}

impl CockpitShell {
    /// GPUI action handler toggling the Cmd+K fuzzy search & command palette (`Cmd+K` / menu).
    pub(super) fn handle_toggle_command_palette(
        &mut self,
        _: &ToggleCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_command_palette(window, cx);
    }

    /// Opens the Cmd+K Command Palette if closed, or dismisses it cleanly and restores terminal focus if open.
    pub(crate) fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.is_some() {
            self.close_command_palette(window, cx);
        } else {
            self.open_command_palette(window, cx);
        }
    }

    /// Shared state transition opening the Cmd+K Command Palette with an optional prefilled query (`RULE-027`).
    pub(super) fn open_command_palette_inner(
        &mut self,
        initial_query: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.prepare_for_full_window_modal(cx);

        let items = self.build_command_palette_static_items();
        let mut palette = CommandPaletteState::new(items);
        palette.populate_session_buddy_sprites(
            self.runtime.controller(),
            &mut self.buddies,
            current_epoch_ms(),
        );
        if let Some(query) = initial_query {
            palette.input.set_query(&query);
            palette.refresh_ranking();
        }
        self.command_palette = Some(palette);
        self.sync_modal_webview_occlusion();
        if self.ambient_sliver.is_visible() {
            self.reschedule_deadline_timer(cx);
        }
    }

    /// Opens the Cmd+K Command Palette and occludes native `WKWebView`s non-destructively.
    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_command_palette_inner(None, cx);
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Clears Command Palette state and restores modal `WKWebView` occlusion, returning `true` if open (`RULE-027`).
    pub(super) fn close_command_palette_state(&mut self) -> bool {
        if self.command_palette.take().is_some() {
            self.sync_modal_webview_occlusion();
            true
        } else {
            false
        }
    }

    /// Closes the Cmd+K Command Palette, restores modal occlusion, and returns focus to the terminal.
    pub(crate) fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_command_palette_state() {
            self.reschedule_deadline_timer(cx);
            self.focus_center_terminal(window, cx);
            cx.notify();
        }
    }

    /// Dismisses the Cmd+K Command Palette when the GPUI window loses macOS focus without stealing foreground activation.
    pub(super) fn close_command_palette_on_blur(&mut self) {
        let _ = self.close_command_palette_state();
    }

    /// Toggles one of the clickable prefix filter chips (`>`, `@`, `#`, `$`) inside the open Command Palette.
    pub(crate) fn toggle_command_palette_prefix(
        &mut self,
        prefix: &str,
        filter: PalettePrefixFilter,
        cx: &mut Context<Self>,
    ) {
        if let Some(palette) = self.command_palette.as_mut() {
            palette.toggle_prefix_filter(prefix, filter);
            cx.notify();
        }
    }

    /// Executes the Command Palette item at `index`, running its secondary action when `secondary` is `true`.
    pub(crate) fn execute_command_palette_index(
        &mut self,
        index: usize,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selected) = self
            .command_palette
            .as_ref()
            .and_then(|palette| palette.ranked_results().get(index))
            .map(|ranked| ranked.item.clone())
        else {
            return;
        };
        self.close_command_palette(window, cx);
        self.execute_command_palette_item(selected, secondary, window, cx);
    }

    /// Builds static Command Palette candidates across Sessions, live terminal text snapshots, synced Tickets, Artifacts/WASM panels, and Quick Actions.
    pub(super) fn build_command_palette_static_items(&mut self) -> Vec<PaletteItem> {
        let raw_session_lines = self
            .runtime
            .snapshot_all_session_recent_lines(RAW_TERMINAL_SNAPSHOT_LINES_PER_SESSION);
        let controller = self.runtime.controller();
        let terminal_snapshots: Vec<SessionTerminalTextSnapshot> = raw_session_lines
            .into_iter()
            .filter_map(|(session_id, raw_lines)| {
                let session = controller.session(session_id)?;
                Some(SessionTerminalTextSnapshot {
                    session_id,
                    session_title: session.title.clone(),
                    host_label: session.host_id.as_str().to_string(),
                    raw_lines,
                })
            })
            .collect();
        let terminal_text_items = build_terminal_text_palette_items(
            &terminal_snapshots,
            MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION,
            MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS,
        );

        let active_session_id = controller.active_session_id();
        let linked_by_ticket = controller.linked_sessions_by_ticket();
        let mut items = Vec::new();

        for (index, session) in controller.sessions().iter().enumerate() {
            let is_active = active_session_id == Some(session.id);
            let cwd = session
                .working_directory
                .as_deref()
                .and_then(decode_working_directory_path);
            let (subtitle, keywords) = format_command_palette_session_meta(
                session.host_id.as_str(),
                session.status,
                cwd.as_deref(),
            );
            items.push(PaletteItem {
                id: format!("session:{}", session.id.raw()),
                category: PaletteCategory::Session,
                title: session.title.clone(),
                subtitle,
                keywords,
                shortcut: None,
                default_priority: u32::try_from(index).unwrap_or(u32::MAX),
                kind: PaletteItemKind::Session {
                    session_id: session.id,
                    status: session.status,
                    is_active,
                },
            });
        }

        items.extend(terminal_text_items);

        let live_sessions_by_pane = self.live_sessions_by_tmux_pane();
        let unattached_panes = self.unattached_live_panes_excluding(&live_sessions_by_pane);
        let unattached_pane_keys: HashSet<(HostId, String)> = unattached_panes
            .iter()
            .map(|pane| (pane.host_id.clone(), pane.tmux_pane_id.clone()))
            .collect();
        for (index, pane) in unattached_panes.iter().enumerate() {
            let mut item = build_attach_pane_palette_item(index, pane);
            if let Some(saved) = self
                .session_history
                .find_by_tmux_pane(&pane.host_id, &pane.tmux_pane_id)
                && saved.title != pane.title
            {
                item.title = format!("Attach: {}", saved.title);
                item.keywords.push(' ');
                item.keywords.push_str(&pane.title);
            }
            items.push(item);
        }

        let now_epoch_ms = current_epoch_ms();
        for (index, entry) in self.session_history.entries().iter().enumerate() {
            if let Some(pane_id) = entry.tmux_pane_id.as_ref()
                && (unattached_pane_keys.contains(&(entry.host_id.clone(), pane_id.clone()))
                    || live_sessions_by_pane
                        .contains_key(&(entry.host_id.clone(), pane_id.clone())))
            {
                continue;
            }
            items.push(build_reopen_session_palette_item(
                index,
                entry,
                now_epoch_ms,
            ));
        }

        for (index, ticket) in self.tickets.records.iter().enumerate() {
            let linked_session_id = linked_by_ticket.get(&ticket.id).copied();
            let link_tag = if linked_session_id.is_some() {
                "linked"
            } else if ticket.open_blocker_count > 0 || !ticket.blocked_by_numbers.is_empty() {
                "blocked"
            } else {
                "ready"
            };
            let labels_joined = ticket.labels.join(" ");
            items.push(PaletteItem {
                id: format!("ticket:{}", ticket.id.as_str()),
                category: PaletteCategory::Ticket,
                title: format!("#{} {}", ticket.number, ticket.title),
                subtitle: format!("{} · {link_tag}", ticket.repository),
                keywords: format!(
                    "ticket issue {} {} {labels_joined}",
                    ticket.number, ticket.repository
                ),
                shortcut: None,
                default_priority: u32::try_from(index).unwrap_or(u32::MAX),
                kind: PaletteItemKind::Ticket {
                    ticket_id: ticket.id.clone(),
                    linked_session_id,
                },
            });
        }

        let mut artifact_priority: u32 = 0;
        if let Some(active_artifact) = self.artifact_panel.active_artifact() {
            let active_label = self
                .artifact_panel
                .custom_title()
                .map(ToString::to_string)
                .unwrap_or_else(|| active_artifact.display_label());
            items.push(PaletteItem {
                id: "artifact:active".into(),
                category: PaletteCategory::Artifact,
                title: format!("Active Artifact: {active_label}"),
                subtitle: format!(
                    "Focus Artifacts tab ({})",
                    active_artifact.kind().badge_label()
                ),
                keywords: "artifact webview preview".into(),
                shortcut: Some("⌘⇧A"),
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::FocusActive),
            });
            artifact_priority = artifact_priority.saturating_add(1);
        }

        let discovered_artifact_items = build_discovered_artifact_palette_items(
            self.runtime.active_session_artifacts(),
            self.runtime.local_host_id(),
            artifact_priority,
        );
        artifact_priority = artifact_priority
            .saturating_add(u32::try_from(discovered_artifact_items.len()).unwrap_or(u32::MAX));
        items.extend(discovered_artifact_items);

        for panel in self.registered_wasm_panels.values() {
            items.push(PaletteItem {
                id: format!("artifact:wasm:{}", panel.id),
                category: PaletteCategory::Artifact,
                title: format!("WASM Panel: {}", panel.title),
                subtitle: panel.path.clone(),
                keywords: format!("artifact wasm panel {}", panel.id),
                shortcut: None,
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenRegisteredWasm {
                    panel_id: panel.id.clone(),
                }),
            });
            artifact_priority = artifact_priority.saturating_add(1);
        }

        if self.artifact_panel.active_artifact().is_some() {
            items.push(PaletteItem {
                id: "artifact:reload".into(),
                category: PaletteCategory::Artifact,
                title: "Reload Active Artifact".into(),
                subtitle: "Reload the headless MCP Artifact host".into(),
                keywords: "artifact reload refresh".into(),
                shortcut: None,
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::ReloadActive),
            });
            artifact_priority = artifact_priority.saturating_add(1);
            items.push(PaletteItem {
                id: "artifact:close".into(),
                category: PaletteCategory::Artifact,
                title: "Close Active Artifact".into(),
                subtitle: "Tear down the headless MCP Artifact host and loopback server".into(),
                keywords: "artifact close unload".into(),
                shortcut: None,
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::CloseActive),
            });
        }

        let unread_attention = controller.unread_attention_count();
        let attention_subtitle = if unread_attention > 0 {
            format!("{unread_attention} Session(s) waiting for input")
        } else {
            "Focus the next Session needing attention".to_string()
        };

        /// Declarative row specification for a built-in Quick Action item.
        struct QuickActionSpec {
            /// Stable deduplication identifier.
            id: &'static str,
            /// Primary Command Palette row title.
            title: &'static str,
            /// Secondary context description.
            subtitle: String,
            /// Space-separated hidden search keywords.
            keywords: &'static str,
            /// Optional trailing macOS shortcut glyph hint.
            shortcut: Option<&'static str>,
            /// Action payload executed on selection.
            kind: PaletteActionKind,
        }

        let mut action_priority: u32 = 0;
        let quick_actions = [
            QuickActionSpec {
                id: "action:new-session",
                title: "New Session",
                subtitle: "Spawn a new local terminal Session".into(),
                keywords: "new spawn terminal shell tab",
                shortcut: Some("⌘N"),
                kind: PaletteActionKind::NewSession,
            },
            QuickActionSpec {
                id: "action:new-browser",
                title: "New Browser",
                subtitle: "Open a new Unified Browser session in Center Stage".into(),
                keywords: "new browser webview tab url web",
                shortcut: None,
                kind: PaletteActionKind::NewBrowser,
            },
            QuickActionSpec {
                id: "action:open-settings",
                title: "Open Settings",
                subtitle: "Open OwO Mux Settings".into(),
                keywords: "settings preferences config mux options owo ui",
                shortcut: Some("⌘,"),
                kind: PaletteActionKind::OpenSettings,
            },
            QuickActionSpec {
                id: "action:session-tracker",
                title: MANAGE_ACTION_TITLE,
                subtitle: "Browse and reopen closed Sessions or unattached live panes".into(),
                keywords: MANAGE_ACTION_KEYWORDS,
                shortcut: Some("⌘⇧S"),
                kind: PaletteActionKind::OpenSessionTracker,
            },
            QuickActionSpec {
                id: "action:jump-attention",
                title: "Jump to Next Attention Session",
                subtitle: attention_subtitle,
                keywords: "attention waiting unread focus alert",
                shortcut: None,
                kind: PaletteActionKind::JumpNextAttention,
            },
            QuickActionSpec {
                id: "action:toggle-sidebar",
                title: "Toggle Sidebar",
                subtitle: "Switch Left Sessions Sidebar between Expanded and Condensed".into(),
                keywords: "sidebar panel condense expand rail",
                shortcut: Some("⌘\\"),
                kind: PaletteActionKind::ToggleSidebar,
            },
            QuickActionSpec {
                id: "action:cycle-panel-layout",
                title: "Cycle Panels",
                subtitle: "Cycle Left Sidebar and Right Drawer across all 4 layouts".into(),
                keywords: "cycle panels layout sidebar drawer right left sliver",
                shortcut: Some("⌘B"),
                kind: PaletteActionKind::CyclePanelLayout,
            },
            QuickActionSpec {
                id: "action:toggle-borderless-fullscreen",
                title: "Toggle Borderless Full Screen",
                subtitle: "Fill the active display on the current Desktop Space without Mission Control swipe".into(),
                keywords: "fullscreen borderless maximize display space window",
                shortcut: Some("⇧⌘F"),
                kind: PaletteActionKind::ToggleBorderlessFullScreen,
            },
            QuickActionSpec {
                id: "action:toggle-right-drawer",
                title: "Toggle Right Drawer",
                subtitle: "Show or hide the Tickets / Artifacts right drawer".into(),
                keywords: "drawer right panel tickets artifacts",
                shortcut: None,
                kind: PaletteActionKind::ToggleRightDrawer,
            },
            QuickActionSpec {
                id: "action:toggle-tickets",
                title: "Toggle Tickets Panel",
                subtitle: "Open or close the Tickets tab in the right drawer".into(),
                keywords: "tickets issues github drawer",
                shortcut: Some("⌘⇧T"),
                kind: PaletteActionKind::ToggleTicketsPanel,
            },
            QuickActionSpec {
                id: "action:open-tickets-kanban",
                title: "Open Tickets Kanban Board",
                subtitle: "Zoom into the 4-column Frontier, Active, Needs Human, and Blocked board"
                    .into(),
                keywords: "tickets kanban board columns frontier active blocked needs human",
                shortcut: Some("⌘⇧K"),
                kind: PaletteActionKind::OpenTicketsKanban,
            },
            QuickActionSpec {
                id: "action:toggle-artifacts",
                title: "Toggle Artifacts Panel",
                subtitle: "Open or close the Artifacts tab in the right drawer".into(),
                keywords: "artifacts webview preview drawer",
                shortcut: Some("⌘⇧A"),
                kind: PaletteActionKind::ToggleArtifactsPanel,
            },
            QuickActionSpec {
                id: "action:toggle-buddies",
                title: "Toggle Buddies",
                subtitle: "Show or hide animated Buddy sprites in the Sidebar".into(),
                keywords: "buddies pets sprites icons",
                shortcut: None,
                kind: PaletteActionKind::ToggleBuddies,
            },
            QuickActionSpec {
                id: "action:toggle-ambient",
                title: "Toggle Ambient Bar",
                subtitle: "Show or hide the top-middle native ambient visualization bar".into(),
                keywords: "ambient sliver bar visualization shader",
                shortcut: Some("⌥⌘V"),
                kind: PaletteActionKind::ToggleAmbientSliver,
            },
            QuickActionSpec {
                id: "action:open-ambient-picker",
                title: "Configure Ambient Styles",
                subtitle: "Open the built-in Ambient configuration Session (owo-mux://ambient)"
                    .into(),
                keywords: "ambient picker style preset zen animation simulation custom",
                shortcut: None,
                kind: PaletteActionKind::OpenAmbientPicker,
            },
            QuickActionSpec {
                id: "action:next-ambient-preset",
                title: "Next Ambient Preset",
                subtitle: format!("Current preset: {}", self.ambient_sliver.preset().label()),
                keywords: "ambient preset cycle visualization",
                shortcut: None,
                kind: PaletteActionKind::NextAmbientPreset,
            },
            QuickActionSpec {
                id: "action:refresh-tickets",
                title: "Refresh All & Redraw Terminal",
                subtitle: "Hard-redraw active terminal, refresh tmux metadata, and sync Tickets"
                    .into(),
                keywords: "refresh reload redraw terminal tmux tickets sync github ghost double text",
                shortcut: Some("⌘R"),
                kind: PaletteActionKind::RefreshTickets,
            },
            QuickActionSpec {
                id: "action:zoom-in-terminal",
                title: "Zoom In Terminal",
                subtitle: format!(
                    "Increase terminal font size (current: {} px)",
                    clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                ),
                keywords: "zoom in font size larger bigger terminal text",
                shortcut: Some("⌘+"),
                kind: PaletteActionKind::ZoomInTerminal,
            },
            QuickActionSpec {
                id: "action:zoom-out-terminal",
                title: "Zoom Out Terminal",
                subtitle: format!(
                    "Decrease terminal font size (current: {} px)",
                    clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                ),
                keywords: "zoom out font size smaller terminal text",
                shortcut: Some("⌘−"),
                kind: PaletteActionKind::ZoomOutTerminal,
            },
            QuickActionSpec {
                id: "action:reset-terminal-zoom",
                title: "Reset Terminal Zoom",
                subtitle: format!("Reset terminal font size to {DEFAULT_TERMINAL_FONT_SIZE_PX} px"),
                keywords: "zoom reset font size default 13 terminal text",
                shortcut: Some("⌘0"),
                kind: PaletteActionKind::ResetTerminalZoom,
            },
            QuickActionSpec {
                id: "action:reset-layout",
                title: "Reset Panel Layout",
                subtitle: "Restore default Sidebar, Right Drawer, and width overrides".into(),
                keywords: "layout reset default panels",
                shortcut: Some("⌘⇧0"),
                kind: PaletteActionKind::ResetLayout,
            },
            QuickActionSpec {
                id: "action:toggle-debug-mode",
                title: "Toggle Debug Mode",
                subtitle: if self.app_settings.debug_mode {
                    "Currently On · Unlocks F3 performance HUD & benchmarks (zero overhead when off)"
                        .into()
                } else {
                    "Currently Off · Unlocks F3 performance HUD & benchmarks (zero overhead when off)"
                        .into()
                },
                keywords: "debug mode developer hud f3 performance benchmark diagnostics fps metrics",
                shortcut: None,
                kind: PaletteActionKind::ToggleDebugMode,
            },
        ];

        for spec in quick_actions {
            items.push(PaletteItem {
                id: spec.id.into(),
                category: PaletteCategory::Action,
                title: spec.title.into(),
                subtitle: spec.subtitle,
                keywords: spec.keywords.into(),
                shortcut: spec.shortcut,
                default_priority: action_priority,
                kind: PaletteItemKind::Action(spec.kind),
            });
            action_priority = action_priority.saturating_add(1);
        }

        for tool in owo_mux_core::OWO_QUICK_OPEN_TOOLS {
            items.push(PaletteItem {
                id: format!("action:open-ui-{}", tool.slug),
                category: PaletteCategory::Action,
                title: format!("Open {}", tool.label),
                subtitle: format!(
                    "Open {} inside Center Stage ({})",
                    tool.label,
                    tool.surface.uri()
                ),
                keywords: tool.keywords.into(),
                shortcut: None,
                default_priority: action_priority,
                kind: PaletteItemKind::Action(PaletteActionKind::OpenUiSurface(tool.surface)),
            });
            action_priority = action_priority.saturating_add(1);
        }
        if self.owo_cli_installed {
            let surface = OwOUiSurface::Approve;
            items.push(PaletteItem {
                id: format!("action:open-ui-{}", surface.as_str()),
                category: PaletteCategory::Action,
                title: format!("Open {}", surface.label()),
                subtitle: format!(
                    "Open {} inside Center Stage ({})",
                    surface.label(),
                    surface.uri()
                ),
                keywords: "owo approvals pending actions review ui".into(),
                shortcut: None,
                default_priority: action_priority,
                kind: PaletteItemKind::Action(PaletteActionKind::OpenUiSurface(surface)),
            });
            action_priority = action_priority.saturating_add(1);
        }
        let suites_config = super::coupled_driver::load_active_suites_config();
        for suite in suites_config.suites {
            let summary = suite.sessions_summary();
            let slug_keywords = suite
                .sessions
                .iter()
                .map(|slug| slug.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            items.push(PaletteItem {
                id: format!("action:launch-suite-{}", suite.slug),
                category: PaletteCategory::Action,
                title: format!("Launch Suite: {}", suite.label),
                subtitle: format!("Open {}/ folder ({summary})", suite.folder_name),
                keywords: format!(
                    "suite launch workspace folder {} {} {slug_keywords}",
                    suite.slug, suite.label
                ),
                shortcut: None,
                default_priority: action_priority,
                kind: PaletteItemKind::Action(PaletteActionKind::LaunchSuite { slug: suite.slug }),
            });
            action_priority = action_priority.saturating_add(1);
        }

        if self.app_settings.debug_mode {
            let debug_actions = [
                QuickActionSpec {
                    id: "action:toggle-debug-hud",
                    title: "Toggle Performance HUD (F3)",
                    subtitle: if self.debug_hud_open {
                        "Currently Open · Hide Minecraft F3-style frame pacing & VT HUD".into()
                    } else {
                        "Currently Closed · Show live frame pacing, bar graph & VT telemetry".into()
                    },
                    keywords: "debug hud f3 fps performance frame graph telemetry overlay",
                    shortcut: Some("F3"),
                    kind: PaletteActionKind::ToggleDebugHud,
                },
                QuickActionSpec {
                    id: "action:run-debug-benchmark",
                    title: "Run Performance Benchmark",
                    subtitle: "Run 4-workload core benchmark suite (< 80 ms) inside the F3 HUD"
                        .into(),
                    keywords: "debug benchmark perf speed vt palette ambient status bar",
                    shortcut: None,
                    kind: PaletteActionKind::RunDebugBenchmark,
                },
            ];
            for spec in debug_actions {
                items.push(PaletteItem {
                    id: spec.id.into(),
                    category: PaletteCategory::Action,
                    title: spec.title.into(),
                    subtitle: spec.subtitle,
                    keywords: spec.keywords.into(),
                    shortcut: spec.shortcut,
                    default_priority: action_priority,
                    kind: PaletteItemKind::Action(spec.kind),
                });
                action_priority = action_priority.saturating_add(1);
            }
        }

        for app in &self.configured_apps {
            let is_running =
                find_matching_session_for_configured_app(self.runtime.controller().sessions(), app)
                    .is_some();
            let base_subtitle = if is_running {
                "Focus external app"
            } else {
                "Launch external app"
            };
            let subtitle = match app.folder.as_deref() {
                Some(folder) => format!("{base_subtitle} · {folder}"),
                None => base_subtitle.to_string(),
            };
            items.push(PaletteItem {
                id: format!("action:app:{}", app.id),
                category: PaletteCategory::Action,
                title: format!("Launch App: {}", app.title),
                subtitle,
                keywords: format!(
                    "app launch external {} {} {}",
                    app.id,
                    app.title,
                    app.folder.as_deref().unwrap_or("")
                ),
                shortcut: None,
                default_priority: action_priority,
                kind: PaletteItemKind::Action(PaletteActionKind::LaunchConfiguredApp {
                    app_id: app.id.clone(),
                }),
            });
            action_priority = action_priority.saturating_add(1);
        }

        if let Some(dir) = default_workspace_presets_dir()
            && let Ok(presets) = list_workspace_presets(&dir)
        {
            for preset in presets {
                let subtitle = if !preset.include.is_empty() {
                    format!(
                        "Workspace preset · includes {} ({} local)",
                        preset.include.join(", "),
                        preset.sessions.len()
                    )
                } else {
                    format!("Workspace preset · {} session(s)", preset.sessions.len())
                };
                items.push(PaletteItem {
                    id: format!("action:preset:{}", preset.slug),
                    category: PaletteCategory::Action,
                    title: format!("Launch Workspace: {}", preset.label),
                    subtitle,
                    keywords: format!(
                        "workspace preset launch {} {} {}",
                        preset.slug,
                        preset.label,
                        preset.include.join(" ")
                    ),
                    shortcut: None,
                    default_priority: action_priority,
                    kind: PaletteItemKind::Action(PaletteActionKind::LaunchWorkspacePreset {
                        slug: preset.slug,
                    }),
                });
                action_priority = action_priority.saturating_add(1);
            }
        }
        items.push(PaletteItem {
            id: "action:preset:save-current".into(),
            category: PaletteCategory::Action,
            title: "Save Current Workspace as Preset".into(),
            subtitle: "Snapshot open folders and sessions to ~/.config/owo/workspaces/default.toml"
                .into(),
            keywords: "workspace preset save snapshot layout sessions folders".into(),
            shortcut: None,
            default_priority: action_priority,
            kind: PaletteItemKind::Action(PaletteActionKind::SaveWorkspacePreset),
        });
        action_priority = action_priority.saturating_add(1);

        for preset in ThemePreset::ALL {
            let is_current = self.theme_preset == preset;
            items.push(PaletteItem {
                id: format!("action:theme:{}", preset.as_str()),
                category: PaletteCategory::Action,
                title: format!("Theme: {}", preset.label()),
                subtitle: if is_current {
                    "Active theme preset".into()
                } else {
                    "Switch cockpit color palette".into()
                },
                keywords: format!(
                    "theme color appearance {} {}",
                    preset.as_str(),
                    preset.label()
                ),
                shortcut: if is_current { Some("active") } else { None },
                default_priority: action_priority,
                kind: PaletteItemKind::Action(PaletteActionKind::SetTheme(preset)),
            });
            action_priority = action_priority.saturating_add(1);
        }

        items
    }

    /// Routes keyboard events while the Command Palette is open, guaranteeing zero keystroke leakage to the terminal PTY.
    pub(super) fn handle_command_palette_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let mods = to_key_modifiers(keystroke.modifiers);

        let Some(palette) = self.command_palette.as_mut() else {
            return;
        };
        let result_count = palette.ranked_results().len();
        let action = palette.input.handle_key(
            keystroke.key.as_str(),
            keystroke.key_char.as_deref(),
            mods,
            result_count,
        );

        match action {
            PaletteKeyAction::PassThroughQuit => {}
            PaletteKeyAction::Dismiss => {
                cx.stop_propagation();
                self.close_command_palette(window, cx);
            }
            PaletteKeyAction::SelectPrev | PaletteKeyAction::SelectNext => {
                palette.scroll_selected_into_view();
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::QueryChanged => {
                palette.refresh_ranking();
                palette.scroll_selected_into_view();
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::SelectionHighlightChanged => {
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::PasteClipboard => {
                self.clipboard_writer.flush();
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && palette.input.paste(&text)
                {
                    palette.refresh_ranking();
                    palette.scroll_selected_into_view();
                    cx.notify();
                }
                cx.stop_propagation();
            }
            PaletteKeyAction::CopySelected => {
                cx.stop_propagation();
                let copy_query = palette.input.is_all_selected();
                let query_copy = palette.input.query().to_string();
                let selected_item = palette.selected_item().map(|entry| entry.item.clone());
                if copy_query && !query_copy.is_empty() {
                    self.clipboard_writer.write(query_copy);
                } else if let Some(item) = selected_item
                    && let Some(text) = self.resolve_palette_copy_text(&item)
                {
                    self.clipboard_writer.write(text);
                    if matches!(item.kind, PaletteItemKind::File { .. }) {
                        self.close_command_palette(window, cx);
                    }
                }
            }
            PaletteKeyAction::ExecutePrimary => {
                cx.stop_propagation();
                let index = palette.input.selected_index();
                self.execute_command_palette_index(index, false, window, cx);
            }
            PaletteKeyAction::ExecuteSecondary => {
                cx.stop_propagation();
                let index = palette.input.selected_index();
                self.execute_command_palette_index(index, true, window, cx);
            }
            PaletteKeyAction::Consumed => {
                cx.stop_propagation();
            }
        }
    }

    /// Resolves clipboard copy text for `Cmd+C` on a Command Palette item (full path for Files, URL for Tickets, title otherwise).
    pub(super) fn resolve_palette_copy_text(&self, item: &PaletteItem) -> Option<String> {
        match &item.kind {
            PaletteItemKind::File {
                root_dir,
                relative_path,
                ..
            } => Some(join_workspace_path(root_dir, relative_path)),
            PaletteItemKind::Ticket { ticket_id, .. } => self
                .tickets
                .records
                .iter()
                .find(|record| &record.id == ticket_id)
                .map(|record| record.url.clone())
                .or_else(|| Some(item.title.clone())),
            PaletteItemKind::ReopenSession(entry) => Some(copy_text_for_history_target(
                entry.working_directory.as_deref(),
                &entry.title,
            )),
            PaletteItemKind::AttachUnattachedPane(pane) => Some(copy_text_for_history_target(
                pane.working_directory.as_deref(),
                &pane.title,
            )),
            PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
                session_id,
                dedup_key,
            }) => self
                .runtime
                .session_artifacts(*session_id)
                .iter()
                .find(|candidate| &candidate.dedup_key == dedup_key)
                .map(|artifact| match &artifact.target {
                    DiscoveredArtifactTarget::FilePath(path) => path.clone(),
                    DiscoveredArtifactTarget::Url(url) => url.clone(),
                    DiscoveredArtifactTarget::RemotePull { .. } => artifact.title.clone(),
                })
                .or_else(|| Some(item.title.clone())),
            _ => Some(item.title.clone()),
        }
    }

    /// Dispatches the selected `PaletteItem` after the Command Palette modal has closed and restored `WKWebView`s.
    pub(super) fn execute_command_palette_item(
        &mut self,
        item: PaletteItem,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item.kind {
            PaletteItemKind::Session { session_id, .. }
            | PaletteItemKind::TerminalText { session_id } => {
                self.focus_session_by_id(session_id, window, cx);
            }
            PaletteItemKind::AttachUnattachedPane(pane) => {
                self.attach_unattached_pane(pane, None, Some(window), cx);
            }
            PaletteItemKind::ReopenSession(entry) => {
                self.reopen_session_from_history(entry, Some(window), cx);
            }
            PaletteItemKind::File {
                root_dir,
                relative_path,
                is_remote,
                ..
            } => {
                if secondary {
                    let full_path = join_workspace_path(&root_dir, &relative_path);
                    if is_remote {
                        match format_shell_path(&full_path) {
                            Ok(formatted) => self.paste_text_to_active(&formatted, cx),
                            Err(err) => {
                                self.set_last_error("cockpit.command_palette", err.to_string());
                                cx.notify();
                            }
                        }
                    } else {
                        self.open_local_path_in_system(&full_path, cx);
                    }
                } else {
                    match format_shell_path(&relative_path) {
                        Ok(formatted) => self.paste_text_to_active(&formatted, cx),
                        Err(err) => {
                            self.set_last_error("cockpit.command_palette", err.to_string());
                            cx.notify();
                        }
                    }
                }
            }
            PaletteItemKind::Ticket { ticket_id, .. } => {
                if self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .contains_key(&ticket_id)
                {
                    self.focus_ticket_by_id(&ticket_id, window, cx);
                } else if let Some(record) = self
                    .tickets
                    .records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id)
                    .cloned()
                {
                    self.select_right_drawer_tab(RightDrawerTab::Tickets, window, cx);
                    self.open_dispatch_launcher(record, window, cx);
                }
            }
            PaletteItemKind::Artifact(action) => match action {
                PaletteArtifactAction::FocusActive
                | PaletteArtifactAction::OpenSampleWasm
                | PaletteArtifactAction::OpenSampleHtml
                | PaletteArtifactAction::OpenFilePicker
                | PaletteArtifactAction::OpenClipboard => {
                    self.select_right_drawer_tab(RightDrawerTab::Artifact, window, cx);
                }
                PaletteArtifactAction::OpenDiscovered {
                    session_id,
                    dedup_key,
                } => {
                    if let Some(artifact) = self
                        .runtime
                        .session_artifacts(session_id)
                        .iter()
                        .find(|candidate| candidate.dedup_key == dedup_key)
                        .cloned()
                    {
                        self.open_discovered_artifact(artifact, window, cx);
                    }
                }
                PaletteArtifactAction::OpenRegisteredWasm { panel_id, .. } => {
                    self.open_registered_wasm_panel(&panel_id, cx);
                }
                PaletteArtifactAction::ReloadActive => self.reload_artifact_panel(cx),
                PaletteArtifactAction::CloseActive => self.close_artifact_panel(window, cx),
            },
            PaletteItemKind::Action(action) => match action {
                PaletteActionKind::NewSession => self.spawn_new_session(window, cx),
                PaletteActionKind::NewBrowser => {
                    if let Err(err) = self.browser_navigate_url(
                        "about:blank".to_string(),
                        Some("Browser".to_string()),
                        cx,
                    ) {
                        self.set_last_error("cockpit.command_palette", err.to_string());
                    }
                    cx.notify();
                }
                PaletteActionKind::OpenSettings => {
                    self.open_mux_settings(Some(window), cx);
                }
                PaletteActionKind::OpenUiSurface(surface) => {
                    if let Err(err) = self.open_ui_webview_session(
                        OwOUiWebViewTarget {
                            surface,
                            path: None,
                        },
                        Some(&mut *window),
                        cx,
                    ) {
                        self.set_last_error("cockpit.command_palette", err.to_string());
                    }
                    self.focus_center_terminal(window, cx);
                    cx.notify();
                }
                PaletteActionKind::LaunchSuite { slug } => {
                    if let Err(err) = self.open_suite_inner(&slug, None, None, Some(window), cx) {
                        self.set_last_error("cockpit.command_palette", err.to_string());
                        cx.notify();
                    }
                }
                PaletteActionKind::OpenSessionTracker => self.open_session_tracker(window, cx),
                PaletteActionKind::ToggleSidebar => self.toggle_sidebar_condensed(window, cx),
                PaletteActionKind::CyclePanelLayout => self.cycle_panel_layout_panels(window, cx),
                PaletteActionKind::ToggleRightDrawer => self.toggle_right_drawer(window, cx),
                PaletteActionKind::ToggleTicketsPanel => self.toggle_tickets_panel(window, cx),
                PaletteActionKind::OpenTicketsKanban => self.open_tickets_kanban(window, cx),
                PaletteActionKind::ToggleArtifactsPanel => self.toggle_artifact_panel(window, cx),
                PaletteActionKind::ToggleBuddies => self.toggle_buddies_panel(window, cx),
                PaletteActionKind::ToggleAmbientSliver => self.toggle_ambient_sliver(window, cx),
                PaletteActionKind::OpenAmbientPicker => self.open_ambient_picker(window, cx),
                PaletteActionKind::NextAmbientPreset => self.next_ambient_preset(window, cx),
                PaletteActionKind::SetTheme(preset) => self.set_theme_preset(preset, cx),
                PaletteActionKind::RefreshTickets => self.refresh_all_and_redraw_terminal(cx),
                PaletteActionKind::ZoomInTerminal => self.zoom_in_terminal_font(Some(window), cx),
                PaletteActionKind::ZoomOutTerminal => self.zoom_out_terminal_font(Some(window), cx),
                PaletteActionKind::ResetTerminalZoom => {
                    self.reset_terminal_font_size(Some(window), cx);
                }
                PaletteActionKind::JumpNextAttention => {
                    self.jump_next_attention_session(window, cx);
                }
                PaletteActionKind::ResetLayout => self.reset_panel_layout(window, cx),
                PaletteActionKind::ToggleDebugMode => self.toggle_debug_mode(cx),
                PaletteActionKind::ToggleDebugHud => self.toggle_debug_hud(cx),
                PaletteActionKind::RunDebugBenchmark => self.trigger_debug_benchmark(cx),
                PaletteActionKind::ToggleBorderlessFullScreen => {
                    self.toggle_borderless_full_screen(window, cx);
                }
                PaletteActionKind::LaunchConfiguredApp { app_id } => {
                    if let Err(err) = self.launch_or_focus_configured_app(&app_id, Some(window), cx)
                    {
                        self.set_last_error("cockpit.command_palette", err.to_string());
                    }
                    cx.notify();
                }
                PaletteActionKind::LaunchWorkspacePreset { slug } => {
                    self.launch_workspace_preset_with_toast(&slug, cx);
                }
                PaletteActionKind::SaveWorkspacePreset => {
                    self.save_workspace_preset_with_toast("default", Some("Default Workspace"), cx);
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MANAGE_ACTION_KEYWORDS, MANAGE_ACTION_TITLE};
    use crate::panels::CommandPaletteState;
    use owo_mux_core::{
        OwOUiSurface, PaletteActionKind, PaletteCategory, PaletteItem, PaletteItemKind,
    };

    #[test]
    fn command_palette_exposes_manage_and_open_owo_control() {
        let mut items = vec![PaletteItem {
            id: "action:session-tracker".into(),
            category: PaletteCategory::Action,
            title: MANAGE_ACTION_TITLE.into(),
            subtitle: "Browse and reopen closed Sessions or unattached live panes".into(),
            keywords: MANAGE_ACTION_KEYWORDS.into(),
            shortcut: Some("⌘⇧S"),
            default_priority: 0,
            kind: PaletteItemKind::Action(PaletteActionKind::OpenSessionTracker),
        }];
        for (idx, tool) in owo_mux_core::OWO_QUICK_OPEN_TOOLS.iter().enumerate() {
            items.push(PaletteItem {
                id: format!("action:open-ui-{}", tool.slug),
                category: PaletteCategory::Action,
                title: format!("Open {}", tool.label),
                subtitle: format!(
                    "Open {} inside Center Stage ({})",
                    tool.label,
                    tool.surface.uri()
                ),
                keywords: tool.keywords.into(),
                shortcut: None,
                default_priority: (idx as u32).saturating_add(1),
                kind: PaletteItemKind::Action(PaletteActionKind::OpenUiSurface(tool.surface)),
            });
        }

        let mut palette = CommandPaletteState::new(items);

        palette.input.set_query("manage");
        palette.refresh_ranking();
        assert!(
            palette.ranked_results().iter().any(|result| matches!(
                result.item.kind,
                PaletteItemKind::Action(PaletteActionKind::OpenSessionTracker)
            )),
            "⌘K Omni-Search must expose Manage (OpenSessionTracker) when querying 'manage'"
        );

        palette.input.set_query("open control");
        palette.refresh_ranking();
        assert!(
            palette.ranked_results().iter().any(|result| matches!(
                result.item.kind,
                PaletteItemKind::Action(PaletteActionKind::OpenUiSurface(OwOUiSurface::Config))
            )),
            "⌘K Omni-Search must expose Open OwO Control when querying 'open control'"
        );
    }
}
