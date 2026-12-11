use owo_mux_core::{SimSessionBackend, SimTerminalBackend, save_sessions_state_atomic};

use super::*;

type SimRuntime = CockpitRuntime<SimSessionBackend, SimTerminalBackend>;

/// Builds an in-memory `CockpitRuntime` backed by simulated Session and Terminal ports.
fn build_sim_runtime() -> Result<SimRuntime, CoreError> {
    let initial_size = TerminalSize::new(80, 24, 8, 16)?;
    Ok(CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        initial_size,
        |size| Ok(SimTerminalBackend::new(size)),
    ))
}

/// Constructs `KeyModifiers` with explicit flags for table-driven shortcut tests.
const fn key_modifiers(platform: bool, control: bool, alt: bool, shift: bool) -> KeyModifiers {
    KeyModifiers {
        control,
        alt,
        shift,
        platform,
    }
}

/// Verifies `Cmd+Up` and `Cmd+Down` resolve to `Previous` and `Next` Session switching.
#[test]
fn cmd_up_and_down_resolve_to_previous_and_next() {
    let cmd_only = key_modifiers(true, false, false, false);
    assert_eq!(
        resolve_session_switch_shortcut("up", cmd_only),
        Some(SessionSwitchDirection::Previous)
    );
    assert_eq!(
        resolve_session_switch_shortcut("down", cmd_only),
        Some(SessionSwitchDirection::Next)
    );
}

/// Verifies legacy `Cmd+Option+Up` and `Cmd+Option+Down` shortcuts continue to resolve.
#[test]
fn cmd_option_up_and_down_resolve_to_previous_and_next() {
    let cmd_option = key_modifiers(true, false, true, false);
    assert_eq!(
        resolve_session_switch_shortcut("up", cmd_option),
        Some(SessionSwitchDirection::Previous)
    );
    assert_eq!(
        resolve_session_switch_shortcut("down", cmd_option),
        Some(SessionSwitchDirection::Next)
    );
}

/// Verifies plain arrows, non-Cmd modifiers, `Cmd+Ctrl`, `Cmd+Shift`, and unrelated keys do not switch Sessions.
#[test]
fn non_session_switch_shortcuts_resolve_to_none() {
    let rejected_cases = [
        ("up", key_modifiers(false, false, false, false)),
        ("down", key_modifiers(false, false, false, false)),
        ("up", key_modifiers(false, false, true, false)),
        ("down", key_modifiers(false, false, true, false)),
        ("up", key_modifiers(false, true, false, false)),
        ("down", key_modifiers(false, true, false, false)),
        ("up", key_modifiers(false, false, false, true)),
        ("down", key_modifiers(false, false, false, true)),
        ("up", key_modifiers(true, true, false, false)),
        ("down", key_modifiers(true, true, false, false)),
        ("up", key_modifiers(true, false, false, true)),
        ("down", key_modifiers(true, false, false, true)),
        ("up", key_modifiers(true, true, true, false)),
        ("down", key_modifiers(true, false, true, true)),
        ("left", key_modifiers(true, false, false, false)),
        ("right", key_modifiers(true, false, false, false)),
        ("n", key_modifiers(true, false, false, false)),
        ("left", key_modifiers(true, false, true, false)),
        ("n", key_modifiers(true, false, true, false)),
    ];

    for (key, modifiers) in rejected_cases {
        assert_eq!(
            resolve_session_switch_shortcut(key, modifiers),
            None,
            "expected ({key:?}, {modifiers:?}) to resolve to None"
        );
    }
}

/// Verifies end-to-end `Cmd+Up`/`Cmd+Down` and `Cmd+Option+Up`/`Cmd+Option+Down` Session wraparound,
/// empty and single-session safety, and plain arrow forwarding to the active PTY without changing active focus.
#[test]
fn session_switch_shortcuts_wrap_and_plain_arrows_forward_to_active_pty() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;

    assert_eq!(
        apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Previous),
        None
    );
    assert_eq!(
        apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Next),
        None
    );

    let s1 = runtime.spawn_local_session("one".into(), None)?;
    assert_eq!(
        apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Previous),
        Some(s1)
    );
    assert_eq!(
        apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Next),
        Some(s1)
    );
    assert_eq!(runtime.controller().active_session_id(), Some(s1));

    let s2 = runtime.spawn_local_session("two".into(), None)?;
    let s3 = runtime.spawn_local_session("three".into(), None)?;
    runtime.focus_session(s1)?;
    assert_eq!(runtime.controller().active_session_id(), Some(s1));

    let cmd_only = key_modifiers(true, false, false, false);
    let cmd_option = key_modifiers(true, false, true, false);
    let plain = key_modifiers(false, false, false, false);

    for (key, modifiers, expected_id) in [
        ("up", cmd_only, s3),
        ("up", cmd_only, s2),
        ("up", cmd_only, s1),
        ("down", cmd_only, s2),
        ("down", cmd_only, s3),
        ("down", cmd_only, s1),
        ("up", cmd_option, s3),
        ("down", cmd_option, s1),
    ] {
        let direction = resolve_session_switch_shortcut(key, modifiers)
            .ok_or_else(|| CoreError::backend("test", "shortcut did not resolve"))?;
        assert_eq!(
            apply_session_switch_direction(&mut runtime, direction),
            Some(expected_id)
        );
        assert_eq!(runtime.controller().active_session_id(), Some(expected_id));
    }

    assert_eq!(resolve_session_switch_shortcut("up", plain), None);
    assert_eq!(resolve_session_switch_shortcut("down", plain), None);

    let sent_up = runtime.send_key_to_active(&TerminalKeyInput {
        key: "up".into(),
        key_char: None,
        modifiers: plain,
    })?;
    let sent_down = runtime.send_key_to_active(&TerminalKeyInput {
        key: "down".into(),
        key_char: None,
        modifiers: plain,
    })?;
    assert!(sent_up);
    assert!(sent_down);
    assert_eq!(runtime.controller().active_session_id(), Some(s1));
    assert_eq!(
        runtime.session_backend().written_input(s1),
        Some(&b"\x1b[A\x1b[B"[..])
    );

    Ok(())
}

/// Verifies `Cmd+Option+V` resolves as the ambient sliver toggle while `Cmd+Shift+V`, `Cmd+V`, plain `v`, and other chords do not.
#[test]
fn ambient_toggle_shortcut_matches_only_cmd_option_v() {
    let cmd_opt = key_modifiers(true, false, true, false);
    assert!(resolve_ambient_toggle_shortcut("v", cmd_opt));
    assert!(resolve_ambient_toggle_shortcut("V", cmd_opt));
    assert!(resolve_ambient_toggle_shortcut("√", cmd_opt));

    let rejected = [
        ("v", key_modifiers(false, false, false, false)),
        ("v", key_modifiers(true, false, false, false)),
        ("v", key_modifiers(true, false, false, true)),
        ("v", key_modifiers(true, true, true, false)),
        ("v", key_modifiers(true, false, true, true)),
        ("v", key_modifiers(false, false, true, false)),
        ("a", cmd_opt),
        ("t", cmd_opt),
    ];
    for (key, modifiers) in rejected {
        assert!(
            !resolve_ambient_toggle_shortcut(key, modifiers),
            "expected ({key:?}, {modifiers:?}) not to trigger ambient toggle"
        );
    }
}

/// Verifies Shift bypass inside mouse-tracking TUIs starts fresh local selections rather than extending old ones.
#[test]
fn shift_bypass_disables_shift_selection_extension_inside_mouse_tracking_tuis() {
    assert!(should_extend_selection_on_shift_click(true, false));
    assert!(!should_extend_selection_on_shift_click(false, false));
    assert!(!should_extend_selection_on_shift_click(true, true));
    assert!(!should_extend_selection_on_shift_click(false, true));
}

/// Verifies `PanelSlot::Sidebar` cannot be hidden, `Expanded <-> Condensed` transitions dismiss incompatible
/// overlays, and inline Buddy polling stays active while the Sidebar remains visible.
#[test]
fn sidebar_never_hides_and_mode_transitions_dismiss_incompatible_overlays() -> Result<(), CoreError>
{
    let mut runtime = build_sim_runtime()?;
    let mut buddies = BuddiesSliverState::new();
    let s1 = runtime.spawn_local_session("one".into(), None)?;
    let _s2 = runtime.spawn_local_session("two".into(), None)?;
    runtime.focus_session(s1)?;

    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    assert!(buddies.poll_frame_changed_if_visible(runtime.controller(), true, 0));

    assert_eq!(
        runtime.toggle_panel(PanelSlot::Sidebar),
        Err(CoreError::backend(
            "set panel visibility",
            "Left Sessions Sidebar cannot be hidden",
        ))
    );
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    assert!(buddies.poll_frame_changed_if_visible(runtime.controller(), true, 500));

    let mut sidebar_rename = Some(InlineSidebarRename::for_session(s1, "one"));
    let mut sidebar_context_menu = Some((
        SidebarContextMenuTarget::Session(s1),
        Point::new(px(24.0), px(48.0)),
    ));
    dismiss_sidebar_overlays_for_mode(
        SidebarMode::Condensed,
        &mut sidebar_rename,
        &mut sidebar_context_menu,
    );
    assert!(sidebar_rename.is_none());
    assert!(sidebar_context_menu.is_none());

    Ok(())
}

#[test]
fn floating_picker_key_routing_dismisses_on_escape_blocks_typing_and_passes_cmd_shortcuts() {
    assert_eq!(
        route_floating_picker_key(true, "\\", key_modifiers(true, false, false, false)),
        BuddyPickerKeyOutcome::PassThrough
    );

    for (key, modifiers) in [
        ("a", key_modifiers(false, false, false, false)),
        ("enter", key_modifiers(false, false, false, false)),
        ("c", key_modifiers(false, true, false, false)),
        ("escape", key_modifiers(false, true, false, false)),
        ("escape", key_modifiers(false, false, true, false)),
        ("escape", key_modifiers(false, false, false, true)),
    ] {
        assert_eq!(
            route_floating_picker_key(true, key, modifiers),
            BuddyPickerKeyOutcome::Consumed,
            "expected ({key:?}, {modifiers:?}) to be consumed without reaching PTY"
        );
    }

    assert_eq!(
        route_floating_picker_key(true, "escape", key_modifiers(false, false, false, false)),
        BuddyPickerKeyOutcome::Dismissed
    );

    assert_eq!(
        route_floating_picker_key(false, "escape", key_modifiers(false, false, false, false)),
        BuddyPickerKeyOutcome::PassThrough
    );
}

#[test]
fn session_context_menu_omits_custom_buddy_picker_actions() -> Result<(), Box<dyn std::error::Error>> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let session_id = controller.create_session(&HostId::new("local"), "API".into(), None)?;
    let entries = build_sidebar_context_menu_entries(
        &SidebarContextMenuTarget::Session(session_id),
        &controller,
        &AgentRegistry::default(),
        "claude",
        &HashSet::new(),
    );
    for entry in &entries {
        if let SidebarContextMenuEntry::Action { id, label, .. } = entry {
            assert_ne!(*id, "sidebar-context-change-character");
            assert!(
                !label.to_lowercase().contains("character")
                    && !label.to_lowercase().contains("buddy"),
                "unexpected buddy/character picker entry in session context menu: {label}"
            );
        }
    }
    Ok(())
}

#[test]
fn sort_discovered_panes_and_titles_preserve_persisted_order_and_clean_local_names() {
    let local = HostId::new("local");
    let devbox = HostId::new("devbox");
    let persisted = vec![
        (
            2usize,
            PersistedSession {
                host_id: local.clone(),
                title: "Frontend".into(),
                user_named: false,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%0".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ),
        (
            0usize,
            PersistedSession {
                host_id: local.clone(),
                title: "Backend".into(),
                user_named: false,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: Some("%5".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ),
    ];

    let make_pane = |host_id: &HostId, session_name: &str, window_name: &str, pane_id: &str| {
        crate::remote_tmux::DiscoveredRemotePane {
            host_id: host_id.clone(),
            pane: owo_mux_core::TmuxPaneInfo {
                session_id: "$0".into(),
                session_name: session_name.into(),
                window_id: "@0".into(),
                window_name: window_name.into(),
                pane_id: pane_id.into(),
                working_directory: None,
                is_dead: false,
                dead_status: None,
                dead_signal: None,
                pane_pid: Some(100),
                current_command: Some("zsh".into()),
                pane_title: None,
            },
        }
    };

    let mut discovered = vec![
        make_pane(&local, "owo-mux-local", "zsh", "%0"),
        make_pane(&local, "owo-mux-local", "zsh", "%9"),
        make_pane(&local, "owo-mux-local", "zsh", "%5"),
    ];
    sort_discovered_panes_by_persisted_order(&mut discovered, &persisted);
    let ordered_ids: Vec<&str> = discovered
        .iter()
        .map(|entry| entry.pane.pane_id.as_str())
        .collect();
    assert_eq!(ordered_ids, vec!["%5", "%0", "%9"]);

    assert_eq!(
        resolve_adopted_pane_title(&discovered[0], &local, Some(&persisted[1].1)),
        "Backend"
    );
    assert_eq!(
        resolve_adopted_pane_title(&discovered[2], &local, None),
        "zsh"
    );
    let remote_pane = make_pane(&devbox, "work", "claude", "%3");
    assert_eq!(
        resolve_adopted_pane_title(&remote_pane, &local, None),
        "work:claude"
    );
}

#[test]
fn attach_tmux_pane_id_enriches_list_sessions_and_single_session_json() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("Local".into(), None)?;
    let s2 = runtime.spawn_local_session("Fallback".into(), None)?;
    let buddies = owo_mux_core::BuddyStateController::new();

    let mut list_payload = execute_list_sessions(runtime.controller(), &buddies, 0, None, None);
    attach_tmux_pane_ids_to_session_list(&mut list_payload, |id| {
        if id == s1 { Some("%0".into()) } else { None }
    });

    let sessions = list_payload
        .as_object()
        .and_then(|obj| obj.get("sessions"))
        .and_then(JsonValue::as_array)
        .ok_or_else(|| CoreError::backend("test", "missing sessions array"))?;
    assert_eq!(sessions.len(), 2);
    assert_eq!(
        sessions[0]
            .as_object()
            .and_then(|obj| obj.get("tmux_pane_id")),
        Some(&JsonValue::String("%0".into()))
    );
    assert_eq!(
        sessions[1]
            .as_object()
            .and_then(|obj| obj.get("tmux_pane_id")),
        Some(&JsonValue::Null)
    );

    let mut single_payload = execute_get_session_status(runtime.controller(), &buddies, 0, s2)
        .map_err(|err| CoreError::backend("test", err.to_string()))?;
    attach_tmux_pane_id_to_session_object(&mut single_payload, Some("%7".into()));
    assert_eq!(
        single_payload
            .as_object()
            .and_then(|obj| obj.get("tmux_pane_id")),
        Some(&JsonValue::String("%7".into()))
    );
    Ok(())
}

#[test]
fn are_all_tmux_hosts_synced_requires_every_configured_tmux_host() -> Result<(), CoreError> {
    let local = HostId::new("local");
    let devbox = HostId::new("devbox");

    let empty_adopted = HashSet::new();
    assert!(are_all_tmux_hosts_synced(&[], &empty_adopted));

    let configured = vec![local.clone(), devbox.clone()];
    assert!(!are_all_tmux_hosts_synced(&configured, &empty_adopted));

    let mut partial = HashSet::new();
    partial.insert(local.clone());
    assert!(!are_all_tmux_hosts_synced(&configured, &partial));

    partial.insert(devbox.clone());
    assert!(are_all_tmux_hosts_synced(&configured, &partial));

    struct IdleTmuxTransport;
    impl crate::remote_tmux::TmuxTransport for IdleTmuxTransport {
        fn connect(&mut self) -> Result<crate::remote_tmux::TmuxTransportConnection, CoreError> {
            Err(CoreError::backend("idle test transport", "offline"))
        }
    }

    let pty_only = MultiHostSessionBackend::new(
        local.clone(),
        crate::local_pty::LocalPtySessionBackend::new(),
    );
    assert!(pty_only.configured_tmux_host_ids().is_empty());

    let local_cfg =
        owo_mux_core::LocalHostConfig::new(local.clone(), "Local").map_err(CoreError::from)?;
    let local_tmux = RemoteTmuxSessionBackend::with_local_transport(
        &local_cfg,
        IdleTmuxTransport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;
    let remote_cfg = owo_mux_core::RemoteHostConfig::new(devbox.clone(), "Dev Box", "devbox")
        .map_err(CoreError::from)?;
    let remote_tmux = RemoteTmuxSessionBackend::with_transport(
        remote_cfg,
        IdleTmuxTransport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;
    let mut with_both = MultiHostSessionBackend::with_local_backend(
        local.clone(),
        LocalSessionBackend::Tmux(local_tmux),
    );
    with_both.add_remote_host(devbox.clone(), remote_tmux);
    assert_eq!(with_both.configured_tmux_host_ids(), vec![local, devbox]);
    Ok(())
}

/// RAII temporary file guard removing a test fixture file on drop.
struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Offline `TmuxTransport` fixture that always fails connect cleanly without touching SSH or local `tmux`.
struct IdleTestTransport;
impl crate::remote_tmux::TmuxTransport for IdleTestTransport {
    fn connect(&mut self) -> Result<crate::remote_tmux::TmuxTransportConnection, CoreError> {
        Err(CoreError::backend("idle test transport", "offline"))
    }
}

/// One-shot scripted `TmuxTransport` fixture backed by in-memory channels (`RULE-027`).
struct OneShotTestTransport(std::sync::Mutex<Option<crate::remote_tmux::TmuxTransportConnection>>);

impl OneShotTestTransport {
    /// Builds a one-shot transport together with `(wire_tx, cmd_rx)` channels for scripted `tmux -C` exchanges.
    fn pair() -> (Self, mpsc::Sender<Vec<u8>>, mpsc::Receiver<String>) {
        use std::io::{self, Read, Write};

        struct ChannelReader {
            rx: mpsc::Receiver<Vec<u8>>,
            buf: Vec<u8>,
            pos: usize,
        }
        impl Read for ChannelReader {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.pos < self.buf.len() {
                    let count = (self.buf.len() - self.pos).min(out.len());
                    out[..count].copy_from_slice(&self.buf[self.pos..self.pos + count]);
                    self.pos += count;
                    return Ok(count);
                }
                match self.rx.recv() {
                    Ok(chunk) if chunk.is_empty() => Ok(0),
                    Ok(chunk) => {
                        self.buf = chunk;
                        self.pos = 0;
                        let count = self.buf.len().min(out.len());
                        out[..count].copy_from_slice(&self.buf[..count]);
                        self.pos = count;
                        Ok(count)
                    }
                    Err(_) => Ok(0),
                }
            }
        }

        struct ChannelWriter {
            tx: mpsc::Sender<String>,
            pending: String,
        }
        impl Write for ChannelWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.pending.push_str(&String::from_utf8_lossy(buf));
                while let Some(newline) = self.pending.find('\n') {
                    let line: String = self.pending.drain(..=newline).collect();
                    self.tx
                        .send(line)
                        .map_err(|err| io::Error::new(io::ErrorKind::BrokenPipe, err))?;
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let (wire_tx, wire_rx) = mpsc::channel::<Vec<u8>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<String>();
        let shutdown_tx = wire_tx.clone();
        let transport = Self(std::sync::Mutex::new(Some(
            crate::remote_tmux::TmuxTransportConnection {
                stdin: Box::new(ChannelWriter {
                    tx: cmd_tx,
                    pending: String::new(),
                }),
                stdout: Box::new(ChannelReader {
                    rx: wire_rx,
                    buf: Vec::new(),
                    pos: 0,
                }),
                shutdown: Box::new(move || {
                    let _ = shutdown_tx.send(Vec::new());
                }),
            },
        )));
        (transport, wire_tx, cmd_rx)
    }
}

impl crate::remote_tmux::TmuxTransport for OneShotTestTransport {
    fn connect(&mut self) -> Result<crate::remote_tmux::TmuxTransportConnection, CoreError> {
        self.0
            .lock()
            .map_err(|_| CoreError::backend("oneshot transport", "poisoned"))?
            .take()
            .ok_or_else(|| CoreError::backend("oneshot transport", "exhausted"))
    }
}

/// Sends a scripted `tmux -C` wire payload and propagates channel closure as a `CoreError` (`RULE-025`).
fn send_test_wire(wire_tx: &mpsc::Sender<Vec<u8>>, payload: &str) -> Result<(), CoreError> {
    wire_tx
        .send(payload.as_bytes().to_vec())
        .map_err(|err| CoreError::backend("send test wire", err.to_string()))
}

#[test]
fn restore_startup_sessions_skips_duplicate_local_spawn_when_local_tmux_is_active()
-> Result<(), CoreError> {
    let local_cfg = owo_mux_core::LocalHostConfig::new(HostId::new("local"), "Local")
        .map_err(CoreError::from)?;
    let local_tmux = RemoteTmuxSessionBackend::with_local_transport(
        &local_cfg,
        IdleTestTransport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;
    let multi = MultiHostSessionBackend::with_local_backend(
        local_cfg.id.clone(),
        LocalSessionBackend::Tmux(local_tmux),
    );
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        local_cfg.to_host(),
        AppSessionBackend::live(multi),
        size,
        AppTerminalBackend::new_live,
    );
    let mut buddies = BuddiesSliverState::new();
    let mut last_error = None;

    let temp_path =
        std::env::temp_dir().join(format!("owo-mux-test-restore-{}.json", std::process::id()));
    let _temp_guard = TempFileGuard(temp_path.clone());
    let saved_state = owo_mux_core::PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: HostId::new("local"),
                title: "zsh #4".into(),
                user_named: false,
                working_directory: Some("/tmp".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%0".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
            PersistedSession {
                host_id: HostId::new("local"),
                title: "Legacy PTY".into(),
                user_named: false,
                working_directory: Some("/tmp".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: None,
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Condensed,
        dismissed_remote_panes: BTreeMap::new(),
    };
    save_sessions_state_atomic(&temp_path, &saved_state)
        .map_err(|err| CoreError::backend("save test sessions", err.to_string()))?;

    let builtin_agents = AgentRegistry::builtin();
    let RestoredStartupSessions {
        pending_remote_sessions: mut pending,
        live_saved_session_slots: live_slots,
        next_session_label_number: next_label,
        sidebar_mode: restored_sidebar_mode,
        dismissed_remote_panes: _,
        saved_remote_roster_hosts: _,
        startup_fallback_shell_pending: _,
        restored_custom_buddies: _,
    } = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        load_startup_sessions_state(Some(&temp_path)),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &builtin_agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );

    assert_eq!(last_error, None);
    assert_eq!(restored_sidebar_mode, SidebarMode::Condensed);
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    assert!(runtime.controller().sessions().is_empty());
    assert!(live_slots.is_empty());
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].0, 0);
    assert_eq!(pending[0].1.tmux_pane_id.as_deref(), Some("%0"));
    assert_eq!(pending[1].0, 1);
    assert_eq!(pending[1].1.tmux_pane_id, None);
    let legacy = take_first_legacy_local_persisted(&mut pending, &HostId::new("local"));
    assert_eq!(
        legacy
            .as_ref()
            .map(|(slot, entry)| (*slot, entry.title.as_str())),
        Some((1, "Legacy PTY"))
    );
    assert_eq!(next_label, 5);

    std::fs::write(
        &temp_path,
        r#"{"version":1,"sidebar_mode":"hidden","sessions":[]}"#,
    )
    .map_err(|err| CoreError::backend("write legacy hidden sessions", err.to_string()))?;
    let restored_hidden = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        load_startup_sessions_state(Some(&temp_path)),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &builtin_agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );
    assert_eq!(last_error, None);
    assert_eq!(restored_hidden.sidebar_mode, SidebarMode::Condensed);
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));

    let missing_path = temp_path.with_file_name("missing-sessions.json");
    let restored_missing = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        load_startup_sessions_state(Some(&missing_path)),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Condensed,
            agents: &builtin_agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );
    assert_eq!(last_error, None);
    assert_eq!(restored_missing.sidebar_mode, SidebarMode::Condensed);
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    Ok(())
}

#[test]
fn restore_startup_sessions_skips_default_local_zsh_when_remote_sessions_are_pending()
-> Result<(), CoreError> {
    let mbp = HostId::new("local");
    let mini = HostId::new("devbox");
    let mut multi =
        MultiHostSessionBackend::new(mbp.clone(), crate::local_pty::LocalPtySessionBackend::new());
    let remote_cfg = owo_mux_core::RemoteHostConfig::new(mini.clone(), "Dev Box", "devbox")
        .map_err(CoreError::from)?;
    let remote_tmux = RemoteTmuxSessionBackend::with_transport(
        remote_cfg.clone(),
        IdleTestTransport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;
    multi.add_remote_host(mini.clone(), remote_tmux);

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(mbp, "MacBook Pro"),
        AppSessionBackend::live(multi),
        size,
        AppTerminalBackend::new_live,
    );
    runtime.register_host(remote_cfg.to_host())?;
    let mut buddies = BuddiesSliverState::new();
    let mut last_error = None;

    let temp_path = std::env::temp_dir().join(format!(
        "owo-mux-test-remote-only-restore-{}.json",
        std::process::id()
    ));
    let _temp_guard = TempFileGuard(temp_path.clone());
    std::fs::write(
        &temp_path,
        r#"{"version":1,"sidebar_mode":"expanded","sessions":[{"host_id":"devbox","title":"Dev Box Agent","working_directory":"/workspace","active":true,"tmux_pane_id":"%7"}]}"#,
    )
    .map_err(|err| CoreError::backend("write remote-only sessions", err.to_string()))?;

    let builtin_agents = AgentRegistry::builtin();
    let restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        load_startup_sessions_state(Some(&temp_path)),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &builtin_agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );

    assert_eq!(last_error, None);
    assert!(
        runtime.controller().sessions().is_empty(),
        "must not spawn an extra local zsh when saved remote sessions are pending"
    );
    assert_eq!(restored.pending_remote_sessions.len(), 1);
    assert_eq!(
        restored.pending_remote_sessions[0]
            .1
            .tmux_pane_id
            .as_deref(),
        Some("%7")
    );
    assert!(restored.startup_fallback_shell_pending);
    assert!(restored.saved_remote_roster_hosts.contains(&mini));
    Ok(())
}

#[test]
fn should_bootstrap_local_tmux_session_defers_when_remote_sessions_or_adopters_exist() {
    let mbp = HostId::new("local");
    let mini = HostId::new("devbox");
    let no_remotes = HashSet::new();
    let with_mini = HashSet::from([mini.clone()]);

    assert!(should_bootstrap_local_tmux_session(
        None,
        &mbp,
        &no_remotes,
        false
    ));
    assert!(!should_bootstrap_local_tmux_session(
        None, &mbp, &with_mini, true
    ));
    assert!(should_bootstrap_local_tmux_session(
        None, &mbp, &with_mini, false
    ));

    let remote_only = PersistedSessionsState {
        sessions: vec![PersistedSession {
            host_id: mini.clone(),
            title: "Mini".into(),
            user_named: false,
            working_directory: None,
            linked_ticket_id: None,
            buddy_species: None,
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: true,
            tmux_pane_id: Some("%1".into()),
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        }],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };
    assert!(!should_bootstrap_local_tmux_session(
        Some(&remote_only),
        &mbp,
        &with_mini,
        false
    ));

    let with_local = PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: mbp.clone(),
                title: "Local".into(),
                user_named: false,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%0".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
            remote_only.sessions[0].clone(),
        ],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };
    assert!(should_bootstrap_local_tmux_session(
        Some(&with_local),
        &mbp,
        &with_mini,
        true
    ));
}

#[test]
fn reconcile_remote_adoption_preserves_saved_order_skips_unrelated_and_supports_close_and_reattach()
-> Result<(), CoreError> {
    let (transport, wire_tx, cmd_rx) = OneShotTestTransport::pair();
    let mbp = HostId::new("local");
    let mini = HostId::new("devbox");
    let remote_cfg = owo_mux_core::RemoteHostConfig::new(mini.clone(), "Dev Box", "devbox")
        .map_err(CoreError::from)?;
    let remote_tmux = RemoteTmuxSessionBackend::with_transport(
        remote_cfg.clone(),
        transport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;
    let mut multi =
        MultiHostSessionBackend::new(mbp.clone(), crate::local_pty::LocalPtySessionBackend::new());
    multi.add_remote_host(mini.clone(), remote_tmux);

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(mbp, "MacBook Pro"),
        AppSessionBackend::live(multi),
        size,
        AppTerminalBackend::new_live,
    );
    runtime.register_host(remote_cfg.to_host())?;
    let mut buddies = BuddiesSliverState::new();
    let mut last_error = None;

    let temp_path = std::env::temp_dir().join(format!(
        "owo-mux-test-remote-roster-{}.json",
        std::process::id()
    ));
    let _temp_guard = TempFileGuard(temp_path.clone());
    let saved_state = PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: mini.clone(),
                title: "Saved First".into(),
                user_named: false,
                working_directory: Some("/workspace/a".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: Some("%1".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
            PersistedSession {
                host_id: mini.clone(),
                title: "Saved Second".into(),
                user_named: false,
                working_directory: Some("/workspace/b".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%2".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::from([(
            mini.clone(),
            BTreeSet::from(["%9".to_string()]),
        )]),
    };
    save_sessions_state_atomic(&temp_path, &saved_state)
        .map_err(|err| CoreError::backend("save roster sessions", err.to_string()))?;

    let builtin_agents = AgentRegistry::builtin();
    let mut restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        load_startup_sessions_state(Some(&temp_path)),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &builtin_agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );
    assert_eq!(last_error, None);
    assert!(runtime.controller().sessions().is_empty());

    send_test_wire(&wire_tx, "%begin 100 1 0\n%end 100 1 0\n")?;
    let cmd1 = cmd_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|err| CoreError::backend("recv pause-after", err.to_string()))?;
    assert!(cmd1.starts_with("refresh-client -f pause-after="));
    send_test_wire(&wire_tx, "%begin 100 2 1\n%end 100 2 1\n")?;

    let cmd2 = cmd_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|err| CoreError::backend("recv list-panes", err.to_string()))?;
    assert!(cmd2.starts_with("list-panes -s -F "));
    send_test_wire(
        &wire_tx,
        concat!(
            "%begin 100 3 1\n",
            "$0\tAI-Welcome-Kit\t@0\tworker-a\t%10\t/workspace/kit\t0\t\t\t1001\tzsh\n",
            "$0\towo-mux\t@1\tsecond\t%2\t/workspace/b\t0\t\t\t1002\tclaude\n",
            "$0\tAI-Welcome-Kit\t@2\tdismissed\t%9\t/workspace/kit\t0\t\t\t1003\tzsh\n",
            "$0\towo-mux\t@3\tfirst\t%1\t/workspace/a\t0\t\t\t1004\tclaude\n",
            "%end 100 3 1\n",
        ),
    )?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while !runtime
        .session_backend()
        .synced_tmux_host_ids()
        .contains(&mini)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        runtime
            .session_backend()
            .synced_tmux_host_ids()
            .contains(&mini)
    );

    let mut pruned_hosts = HashSet::new();
    let mut unadopted = Vec::new();
    let outcome = reconcile_discovered_panes_into_runtime(
        &mut runtime,
        &mut buddies.controller,
        &mut restored.pending_remote_sessions,
        &mut restored.live_saved_session_slots,
        false,
        false,
        &mut pruned_hosts,
        &mut restored.saved_remote_roster_hosts,
        &mut restored.dismissed_remote_panes,
        &mut unadopted,
        &mut restored.startup_fallback_shell_pending,
        &mut restored.next_session_label_number,
    );
    assert!(outcome.first_error.is_none());
    assert!(outcome.adopted_any);
    assert!(!outcome.spawned_fallback_shell);
    assert!(!restored.startup_fallback_shell_pending);

    let titles: Vec<&str> = runtime
        .controller()
        .sessions()
        .iter()
        .map(|session| session.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Saved First", "Saved Second"]);

    let unadopted_ids: BTreeSet<&str> = unadopted
        .iter()
        .map(|pane| pane.pane.pane_id.as_str())
        .collect();
    assert_eq!(unadopted_ids, BTreeSet::from(["%9", "%10"]));

    let second_id = runtime.controller().sessions()[1].id;
    let closed_info = runtime.session_backend().session_pane_info(second_id);
    assert_eq!(
        closed_info
            .as_ref()
            .map(|(pane, adopted)| (pane.pane.pane_id.as_str(), *adopted)),
        Some(("%2", true))
    );
    runtime.close_session(second_id)?;
    let local_host_id = runtime.local_host_id().clone();
    record_closed_remote_pane(
        &local_host_id,
        closed_info,
        &mut restored.dismissed_remote_panes,
        &mut restored.saved_remote_roster_hosts,
        &mut unadopted,
    );
    assert!(owo_mux_core::is_remote_pane_dismissed(
        &restored.dismissed_remote_panes,
        &mini,
        "%2"
    ));
    assert!(unadopted.iter().any(|pane| pane.pane.pane_id == "%2"));

    while let Ok(cmd) = cmd_rx.recv_timeout(Duration::from_millis(80)) {
        assert!(
            !cmd.starts_with("kill-pane"),
            "closing adopted remote pane must never send kill-pane, got: {cmd}"
        );
    }

    let reattached_id = attach_unadopted_remote_pane_in_runtime(
        &mut runtime,
        &mut unadopted,
        &mut restored.dismissed_remote_panes,
        &mini,
        "%2",
    )?;
    assert_eq!(
        runtime
            .session_backend()
            .session_tmux_pane_id(reattached_id)
            .as_deref(),
        Some("%2")
    );
    assert!(!owo_mux_core::is_remote_pane_dismissed(
        &restored.dismissed_remote_panes,
        &mini,
        "%2"
    ));
    assert!(!unadopted.iter().any(|pane| pane.pane.pane_id == "%2"));

    let unadopted_before_err = unadopted.clone();
    let dismissed_before_err = restored.dismissed_remote_panes.clone();
    let sessions_before_err = runtime.controller().sessions().len();
    let missing_err = attach_unadopted_remote_pane_in_runtime(
        &mut runtime,
        &mut unadopted,
        &mut restored.dismissed_remote_panes,
        &mini,
        "%999",
    );
    assert!(matches!(missing_err, Err(CoreError::BackendFailure { .. })));
    assert_eq!(unadopted, unadopted_before_err);
    assert_eq!(restored.dismissed_remote_panes, dismissed_before_err);
    assert_eq!(runtime.controller().sessions().len(), sessions_before_err);
    Ok(())
}

#[test]
fn reconcile_spawns_fallback_local_shell_when_remote_host_syncs_with_zero_sessions()
-> Result<(), CoreError> {
    let (transport, wire_tx, cmd_rx) = OneShotTestTransport::pair();
    let mbp = HostId::new("local");
    let mini = HostId::new("devbox");
    let remote_cfg = owo_mux_core::RemoteHostConfig::new(mini.clone(), "Dev Box", "devbox")
        .map_err(CoreError::from)?;
    let remote_tmux = RemoteTmuxSessionBackend::with_transport(
        remote_cfg.clone(),
        transport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;
    let mut multi =
        MultiHostSessionBackend::new(mbp.clone(), crate::local_pty::LocalPtySessionBackend::new());
    multi.add_remote_host(mini.clone(), remote_tmux);

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(mbp.clone(), "MacBook Pro"),
        AppSessionBackend::live(multi),
        size,
        AppTerminalBackend::new_live,
    );
    runtime.register_host(remote_cfg.to_host())?;
    let mut buddies = BuddiesSliverState::new();
    let mut last_error = None;

    let builtin_agents = AgentRegistry::builtin();
    let mut restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        None,
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &builtin_agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );
    assert_eq!(last_error, None);
    assert!(runtime.controller().sessions().is_empty());
    assert!(restored.startup_fallback_shell_pending);

    send_test_wire(&wire_tx, "%begin 100 1 0\n%end 100 1 0\n")?;
    let _ = cmd_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|err| CoreError::backend("recv pause", err.to_string()))?;
    send_test_wire(&wire_tx, "%begin 100 2 1\n%end 100 2 1\n")?;
    let _ = cmd_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|err| CoreError::backend("recv list", err.to_string()))?;
    send_test_wire(&wire_tx, "%begin 100 3 1\n%end 100 3 1\n")?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while !runtime
        .session_backend()
        .synced_tmux_host_ids()
        .contains(&mini)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut pruned_hosts = HashSet::new();
    let mut unadopted = Vec::new();
    let outcome = reconcile_discovered_panes_into_runtime(
        &mut runtime,
        &mut buddies.controller,
        &mut restored.pending_remote_sessions,
        &mut restored.live_saved_session_slots,
        false,
        false,
        &mut pruned_hosts,
        &mut restored.saved_remote_roster_hosts,
        &mut restored.dismissed_remote_panes,
        &mut unadopted,
        &mut restored.startup_fallback_shell_pending,
        &mut restored.next_session_label_number,
    );
    assert!(outcome.first_error.is_none());
    assert!(outcome.spawned_fallback_shell);
    assert!(!restored.startup_fallback_shell_pending);
    assert_eq!(runtime.controller().sessions().len(), 1);
    assert_eq!(runtime.controller().sessions()[0].host_id, mbp);
    Ok(())
}

#[test]
fn copy_visible_screen_shortcut_matches_only_cmd_shift_c() {
    let cmd_shift = key_modifiers(true, false, false, true);
    assert!(is_copy_visible_screen_shortcut("c", cmd_shift));
    assert!(is_copy_visible_screen_shortcut("C", cmd_shift));

    assert!(!is_copy_visible_screen_shortcut(
        "c",
        key_modifiers(true, false, false, false)
    ));
    assert!(!is_copy_visible_screen_shortcut(
        "c",
        key_modifiers(true, true, false, true)
    ));
    assert!(!is_copy_visible_screen_shortcut(
        "c",
        key_modifiers(true, false, true, true)
    ));
    assert!(!is_copy_visible_screen_shortcut(
        "c",
        key_modifiers(false, true, false, true)
    ));
    assert!(!is_copy_visible_screen_shortcut("v", cmd_shift));
}

#[test]
fn copy_as_markdown_shortcut_matches_only_cmd_option_shift_c() {
    let cmd_opt_shift = key_modifiers(true, false, true, true);
    assert!(is_copy_as_markdown_shortcut("c", cmd_opt_shift));
    assert!(is_copy_as_markdown_shortcut("C", cmd_opt_shift));
    assert!(is_copy_as_markdown_shortcut("Ç", cmd_opt_shift));
    assert!(!is_copy_visible_screen_shortcut("c", cmd_opt_shift));

    assert!(!is_copy_as_markdown_shortcut(
        "c",
        key_modifiers(true, false, false, true)
    ));
    assert!(!is_copy_as_markdown_shortcut(
        "c",
        key_modifiers(true, false, true, false)
    ));
    assert!(!is_copy_as_markdown_shortcut(
        "c",
        key_modifiers(true, true, true, true)
    ));
    assert!(!is_copy_as_markdown_shortcut(
        "c",
        key_modifiers(false, false, true, true)
    ));
    assert!(!is_copy_as_markdown_shortcut("v", cmd_opt_shift));
}

#[test]
fn cmd_click_open_url_gesture_requires_plain_cmd_click() {
    let cmd_only = key_modifiers(true, false, false, false);
    assert!(is_cmd_link_modifier_active(cmd_only));
    assert!(!is_cmd_link_modifier_active(key_modifiers(
        false, false, false, false
    )));
    assert!(!is_cmd_link_modifier_active(key_modifiers(
        true, false, false, true
    )));
    assert!(!is_cmd_link_modifier_active(key_modifiers(
        true, false, true, false
    )));
    assert!(!is_cmd_link_modifier_active(key_modifiers(
        true, true, false, false
    )));

    assert!(!is_cmd_click_open_url_gesture(0, cmd_only));
    assert!(is_cmd_click_open_url_gesture(1, cmd_only));
    assert!(is_cmd_click_open_url_gesture(2, cmd_only));
    assert!(!is_cmd_click_open_url_gesture(
        1,
        key_modifiers(false, false, false, false)
    ));
    assert!(!is_cmd_click_open_url_gesture(
        1,
        key_modifiers(true, false, false, true)
    ));
    assert!(!is_cmd_click_open_url_gesture(
        1,
        key_modifiers(true, false, true, false)
    ));
    assert!(!is_cmd_click_open_url_gesture(
        1,
        key_modifiers(true, true, false, false)
    ));
}

#[test]
fn refresh_all_shortcut_binds_cmd_r_and_cmd_shift_r_anywhere_without_ctrl_or_alt() {
    let cmd_only = key_modifiers(true, false, false, false);
    let cmd_shift = key_modifiers(true, false, false, true);
    let ctrl_only = key_modifiers(false, true, false, false);
    let cmd_ctrl = key_modifiers(true, true, false, false);
    let cmd_alt = key_modifiers(true, false, true, false);
    let cmd_alt_shift = key_modifiers(true, false, true, true);
    let plain = key_modifiers(false, false, false, false);

    assert!(is_refresh_all_shortcut("r", cmd_only));
    assert!(is_refresh_all_shortcut("R", cmd_only));
    assert!(is_refresh_all_shortcut("r", cmd_shift));
    assert!(is_refresh_all_shortcut("R", cmd_shift));

    assert!(!is_refresh_all_shortcut("r", plain));
    assert!(!is_refresh_all_shortcut("r", ctrl_only));
    assert!(!is_refresh_all_shortcut("r", cmd_ctrl));
    assert!(!is_refresh_all_shortcut("r", cmd_alt));
    assert!(!is_refresh_all_shortcut("r", cmd_alt_shift));
    assert!(!is_refresh_all_shortcut("t", cmd_only));
    assert!(!is_refresh_all_shortcut("t", cmd_shift));
}

#[test]
fn terminal_zoom_shortcuts_match_cmd_plus_minus_zero_and_preserve_cmd_shift_zero() {
    let cmd_only = key_modifiers(true, false, false, false);
    let cmd_shift = key_modifiers(true, false, false, true);
    let cmd_ctrl = key_modifiers(true, true, false, false);
    let cmd_alt = key_modifiers(true, false, true, false);
    let ctrl_only = key_modifiers(false, true, false, false);
    let plain = key_modifiers(false, false, false, false);

    assert_eq!(
        resolve_terminal_zoom_shortcut("=", cmd_only),
        Some(TerminalZoomShortcut::ZoomIn)
    );
    assert_eq!(
        resolve_terminal_zoom_shortcut("+", cmd_only),
        Some(TerminalZoomShortcut::ZoomIn)
    );
    assert_eq!(
        resolve_terminal_zoom_shortcut("=", cmd_shift),
        Some(TerminalZoomShortcut::ZoomIn)
    );
    assert_eq!(
        resolve_terminal_zoom_shortcut("+", cmd_shift),
        Some(TerminalZoomShortcut::ZoomIn)
    );
    assert_eq!(
        resolve_terminal_zoom_shortcut("NumpadAdd", cmd_only),
        Some(TerminalZoomShortcut::ZoomIn)
    );

    assert_eq!(
        resolve_terminal_zoom_shortcut("-", cmd_only),
        Some(TerminalZoomShortcut::ZoomOut)
    );
    assert_eq!(
        resolve_terminal_zoom_shortcut("NumpadSubtract", cmd_only),
        Some(TerminalZoomShortcut::ZoomOut)
    );
    assert_eq!(resolve_terminal_zoom_shortcut("-", cmd_shift), None);

    assert_eq!(
        resolve_terminal_zoom_shortcut("0", cmd_only),
        Some(TerminalZoomShortcut::Reset)
    );
    assert_eq!(
        resolve_terminal_zoom_shortcut("Numpad0", cmd_only),
        Some(TerminalZoomShortcut::Reset)
    );
    assert_eq!(resolve_terminal_zoom_shortcut("0", cmd_shift), None);

    assert_eq!(resolve_terminal_zoom_shortcut("=", plain), None);
    assert_eq!(resolve_terminal_zoom_shortcut("=", ctrl_only), None);
    assert_eq!(resolve_terminal_zoom_shortcut("=", cmd_ctrl), None);
    assert_eq!(resolve_terminal_zoom_shortcut("=", cmd_alt), None);
    assert_eq!(resolve_terminal_zoom_shortcut("-", cmd_alt), None);
    assert_eq!(resolve_terminal_zoom_shortcut("0", cmd_ctrl), None);
}

#[test]
fn compute_next_shell_deadline_ms_selects_earliest_due_or_idle_heartbeat_ceiling() {
    assert_eq!(
        compute_next_shell_deadline_ms(1_000, None, None, None, None, None, None, None),
        1_000 + UI_HEARTBEAT_IDLE_INTERVAL_MS
    );
    assert_eq!(
        compute_next_shell_deadline_ms(
            1_000,
            Some(1_125),
            Some(1_041),
            Some(4_500),
            Some(2_000),
            Some(3_000),
            Some(1_250),
            Some(7_000),
        ),
        1_041
    );
    assert_eq!(
        compute_next_shell_deadline_ms(
            1_000,
            Some(1_125),
            None,
            Some(4_500),
            Some(2_000),
            Some(3_000),
            Some(1_250),
            None,
        ),
        1_125
    );
    assert_eq!(
        compute_next_shell_deadline_ms(
            1_000,
            None,
            None,
            Some(1_500),
            Some(1_800),
            None,
            Some(1_250),
            Some(1_100),
        ),
        1_100
    );
    assert_eq!(
        compute_next_shell_deadline_ms(
            1_000,
            None,
            None,
            Some(9_000),
            None,
            Some(5_000),
            None,
            None,
        ),
        1_000 + UI_HEARTBEAT_IDLE_INTERVAL_MS
    );
}

#[test]
fn plain_command_shortcuts_retire_cmd_digits_and_cmd_shift_u_while_preserving_active_bindings() {
    let cmd_only = key_modifiers(true, false, false, false);
    let cmd_shift = key_modifiers(true, false, false, true);

    for digit in ["1", "2", "3", "4", "5", "6", "7", "8", "9"] {
        assert_eq!(
            resolve_plain_command_shortcut(digit, cmd_only),
            None,
            "expected Cmd+{digit} shortcut to be retired"
        );
    }
    assert_eq!(resolve_plain_command_shortcut("u", cmd_shift), None);
    assert_eq!(resolve_plain_command_shortcut("U", cmd_shift), None);
    assert_eq!(resolve_plain_command_shortcut("u", cmd_only), None);

    assert_eq!(
        resolve_plain_command_shortcut("n", cmd_only),
        Some(PlainCommandShortcut::NewSession)
    );
    // Plain Cmd+S (Save) and Cmd+M (Minimize) are un-hijacked for native macOS behavior.
    assert_eq!(resolve_plain_command_shortcut("s", cmd_only), None);
    assert_eq!(resolve_plain_command_shortcut("S", cmd_only), None);
    assert_eq!(resolve_plain_command_shortcut("s", cmd_shift), None);
    assert_eq!(
        resolve_plain_command_shortcut("s", key_modifiers(false, false, false, false)),
        None
    );
    let cmd_opt = key_modifiers(true, false, true, false);
    assert!(is_toggle_system_monitor_shortcut("s", cmd_opt));
    assert!(is_toggle_system_monitor_shortcut("S", cmd_opt));
    assert!(is_toggle_system_monitor_shortcut("ß", cmd_opt));
    assert!(!is_toggle_system_monitor_shortcut("s", cmd_only));
    assert!(is_paste_plain_text_shortcut("v", cmd_shift));
    assert!(is_paste_plain_text_shortcut("V", cmd_shift));
    assert!(!is_paste_plain_text_shortcut("v", cmd_only));

    assert!(is_toggle_session_tracker_shortcut("s", cmd_shift));
    assert!(is_toggle_session_tracker_shortcut("S", cmd_shift));
    assert!(!is_toggle_session_tracker_shortcut("s", cmd_only));
    assert!(!is_toggle_session_tracker_shortcut(
        "s",
        key_modifiers(true, true, false, true)
    ));
    assert!(!is_toggle_session_tracker_shortcut(
        "s",
        key_modifiers(true, false, true, true)
    ));
    assert!(!is_toggle_session_tracker_shortcut(
        "s",
        key_modifiers(false, false, false, true)
    ));
    assert!(!is_toggle_session_tracker_shortcut("m", cmd_shift));

    assert!(is_toggle_borderless_fullscreen_shortcut("enter", cmd_opt));
    assert!(is_toggle_borderless_fullscreen_shortcut("return", cmd_opt));
    assert!(!is_toggle_borderless_fullscreen_shortcut("f", cmd_shift));
    assert!(!is_toggle_borderless_fullscreen_shortcut("enter", cmd_only));
    assert!(!is_toggle_borderless_fullscreen_shortcut(
        "enter",
        key_modifiers(true, true, true, false)
    ));
    assert!(!is_toggle_borderless_fullscreen_shortcut(
        "enter",
        key_modifiers(true, false, true, true)
    ));

    assert_eq!(
        resolve_toast_bottom_inset_px(true, false),
        STATUS_BAR_HEIGHT_PX
    );
    assert_eq!(
        resolve_toast_bottom_inset_px(true, true),
        STATUS_BAR_HEIGHT_PX
    );
    assert_eq!(resolve_toast_bottom_inset_px(false, false), 0.0);
    assert_eq!(
        resolve_toast_bottom_inset_px(false, true),
        STATUS_BAR_HEIGHT_PX
    );
    assert_eq!(
        sidebar_breathing_next_deadline_ms(1_000, false, false),
        None
    );
    assert_eq!(
        sidebar_breathing_next_deadline_ms(1_000, true, false),
        None
    );
    assert_eq!(
        sidebar_breathing_next_deadline_ms(1_000, false, true),
        Some(1_000 + crate::theme::BREATHING_FRAME_INTERVAL_MS)
    );
    assert_eq!(
        sidebar_breathing_next_deadline_ms(u64::MAX, true, true),
        Some(u64::MAX)
    );
    assert_eq!(status_bar_breathing_next_deadline_ms(1_000, false), None);
    assert_eq!(
        status_bar_breathing_next_deadline_ms(1_000, true),
        Some(1_000 + crate::theme::BREATHING_FRAME_INTERVAL_MS)
    );
    assert_eq!(
        status_bar_breathing_next_deadline_ms(u64::MAX, true),
        Some(u64::MAX)
    );
    assert!(should_refresh_daily_audit_cache(None, 1_000, (2026, 4, 10)));
    let fresh_cache = CachedDailyAuditStatus {
        result: Some(DailyAuditProbeResult {
            repo_label: "acme/widget".to_string(),
            evaluated_today_ymd: (2026, 4, 10),
            status: None,
        }),
        fetched_at_ms: 1_000,
    };
    assert!(!should_refresh_daily_audit_cache(
        Some(&fresh_cache),
        1_000 + DAILY_AUDIT_REFRESH_INTERVAL_MS - 1,
        (2026, 4, 10)
    ));
    assert!(should_refresh_daily_audit_cache(
        Some(&fresh_cache),
        1_000 + DAILY_AUDIT_REFRESH_INTERVAL_MS,
        (2026, 4, 10)
    ));
    assert!(should_refresh_daily_audit_cache(
        Some(&fresh_cache),
        2_000,
        (2026, 4, 11)
    ));
    assert_eq!(
        plan_daily_audit_nudge_action(
            true,
            DetectedAgentKind::ClaudeCode,
            SessionStatus::NeedsAttention
        ),
        DailyAuditNudgePlan::RejectExternalApp
    );
    assert_eq!(
        plan_daily_audit_nudge_action(
            false,
            DetectedAgentKind::Shell,
            SessionStatus::NeedsAttention
        ),
        DailyAuditNudgePlan::RejectPlainShell
    );
    assert_eq!(
        plan_daily_audit_nudge_action(false, DetectedAgentKind::ClaudeCode, SessionStatus::Stopped),
        DailyAuditNudgePlan::RejectStopped
    );
    assert_eq!(
        plan_daily_audit_nudge_action(false, DetectedAgentKind::ClaudeCode, SessionStatus::Running),
        DailyAuditNudgePlan::PasteOnlyBusy
    );
    assert_eq!(
        plan_daily_audit_nudge_action(false, DetectedAgentKind::ClaudeCode, SessionStatus::Error),
        DailyAuditNudgePlan::PasteAndSubmit
    );
    assert_eq!(
        plan_daily_audit_nudge_action(
            false,
            DetectedAgentKind::GeminiAntigravity,
            SessionStatus::NeedsAttention
        ),
        DailyAuditNudgePlan::PasteAndSubmit
    );
    assert_eq!(
        copy_text_for_history_target(Some("  /workspace/Office  "), "Fallback"),
        "/workspace/Office"
    );
    assert_eq!(
        copy_text_for_history_target(Some("   "), "Fallback Title"),
        "Fallback Title"
    );
    assert_eq!(
        copy_text_for_history_target(None, "Fallback Title"),
        "Fallback Title"
    );
    assert_eq!(
        resolve_plain_command_shortcut("w", cmd_only),
        Some(PlainCommandShortcut::CloseSession)
    );
    assert_eq!(
        resolve_cmd_w_target(
            &owo_mux_core::CenterStageView::WebViewSession {
                session_id: SessionId::new(7),
                target: owo_mux_core::OwOUiWebViewTarget {
                    surface: OwOUiSurface::Mux,
                    path: None,
                },
            },
            Some(SessionId::new(7)),
        ),
        CmdWTarget::CloseSession(SessionId::new(7))
    );
    assert_eq!(
        resolve_cmd_w_target(
            &owo_mux_core::CenterStageView::Artifact {
                path: PathBuf::from("/workspace/report.html"),
                title: "Report".into(),
            },
            Some(SessionId::new(7)),
        ),
        CmdWTarget::CloseCenterStageTab
    );
    assert_eq!(
        resolve_cmd_w_target(
            &owo_mux_core::CenterStageView::Terminal,
            Some(SessionId::new(7)),
        ),
        CmdWTarget::CloseSession(SessionId::new(7))
    );
    assert_eq!(
        resolve_cmd_w_target(&owo_mux_core::CenterStageView::Terminal, None),
        CmdWTarget::None
    );
    assert_eq!(resolve_plain_command_shortcut("b", cmd_only), None);
    assert_eq!(resolve_plain_command_shortcut("B", cmd_only), None);
    assert_eq!(resolve_plain_command_shortcut("b", cmd_shift), None);
    assert_eq!(resolve_plain_command_shortcut("\\", cmd_only), None);
    // Plain Cmd+M is un-hijacked for macOS Minimize; Cmd+K is owned by global ToggleCommandPalette.
    assert_eq!(resolve_plain_command_shortcut("m", cmd_only), None);
    assert_eq!(resolve_plain_command_shortcut("M", cmd_only), None);
    assert_eq!(resolve_plain_command_shortcut("m", cmd_shift), None);
    assert_eq!(resolve_plain_command_shortcut("k", cmd_only), None);
    assert_eq!(resolve_plain_command_shortcut("K", cmd_only), None);
    assert_eq!(
        resolve_plain_command_shortcut("a", cmd_only),
        Some(PlainCommandShortcut::SelectAll)
    );
    assert_eq!(
        resolve_plain_command_shortcut("A", cmd_only),
        Some(PlainCommandShortcut::SelectAll)
    );
    assert_eq!(
        resolve_plain_command_shortcut("c", cmd_only),
        Some(PlainCommandShortcut::Copy)
    );
    assert_eq!(
        resolve_plain_command_shortcut("C", cmd_only),
        Some(PlainCommandShortcut::Copy)
    );
    assert_eq!(
        resolve_plain_command_shortcut("x", cmd_only),
        Some(PlainCommandShortcut::Cut)
    );
    assert_eq!(
        resolve_plain_command_shortcut("X", cmd_only),
        Some(PlainCommandShortcut::Cut)
    );
    assert_eq!(
        resolve_plain_command_shortcut("v", cmd_only),
        Some(PlainCommandShortcut::Paste)
    );
    assert_eq!(
        resolve_plain_command_shortcut("V", cmd_only),
        Some(PlainCommandShortcut::Paste)
    );
    assert_eq!(
        resolve_plain_command_shortcut(
            "V",
            KeyModifiers {
                platform: true,
                shift: true,
                ..KeyModifiers::default()
            },
        ),
        None
    );

    for edit_shortcut in [
        PlainCommandShortcut::SelectAll,
        PlainCommandShortcut::Copy,
        PlainCommandShortcut::Cut,
        PlainCommandShortcut::Paste,
    ] {
        // Active WKWebView (Settings / OwO Control / Artifact) defers standard edit chords to AppKit.
        assert!(should_defer_plain_command_shortcut_to_webview(
            edit_shortcut,
            false,
            false,
        ));
        // Normal terminal center stage still handles terminal Copy/Paste/Cut/SelectAll.
        assert!(!should_defer_plain_command_shortcut_to_webview(
            edit_shortcut,
            true,
            false,
        ));
        // Docked Right Panel Helper PTY still receives Copy/Paste/Cut/SelectAll even while a WebView is open in Center Stage.
        assert!(!should_defer_plain_command_shortcut_to_webview(
            edit_shortcut,
            false,
            true,
        ));
    }

    // Non-edit cockpit shortcuts remain active even while viewing a Center Stage WKWebView.
    for nav_shortcut in [
        PlainCommandShortcut::NewSession,
        PlainCommandShortcut::CloseSession,
    ] {
        assert!(!should_defer_plain_command_shortcut_to_webview(
            nav_shortcut,
            false,
            false,
        ));
    }

    assert_eq!(
        resolve_plain_command_shortcut("n", key_modifiers(true, true, false, false)),
        None
    );
    assert_eq!(
        resolve_plain_command_shortcut("n", key_modifiers(true, false, true, false)),
        None
    );
    assert_eq!(
        resolve_plain_command_shortcut("n", key_modifiers(true, false, false, true)),
        None
    );
    assert_eq!(
        resolve_plain_command_shortcut("n", key_modifiers(false, false, false, false)),
        None
    );
}

#[test]
fn build_discovered_artifact_palette_items_projects_valid_html_artifacts_and_drops_degenerate_titles()
 {
    let local_host = HostId::new("local");
    let session_id = SessionId::new(4);
    let discovered = vec![
        DiscoveredArtifact {
            session_id,
            host_id: local_host.clone(),
            title: "Architecture Overview".into(),
            kind: owo_mux_core::DiscoveredArtifactKind::Html,
            source: owo_mux_core::DiscoveredArtifactSource::ArtifactBlock,
            target: DiscoveredArtifactTarget::FilePath("/workspace/docs/arch.html".into()),
            dedup_key: "file:/workspace/docs/arch.html".into(),
            last_seen_seq: 12,
            is_remote_file: false,
        },
        DiscoveredArtifact {
            session_id,
            host_id: local_host.clone(),
            title: "...".into(),
            kind: owo_mux_core::DiscoveredArtifactKind::Html,
            source: owo_mux_core::DiscoveredArtifactSource::Text,
            target: DiscoveredArtifactTarget::FilePath("/workspace/docs/degenerate.html".into()),
            dedup_key: "file:/workspace/docs/degenerate.html".into(),
            last_seen_seq: 11,
            is_remote_file: false,
        },
        DiscoveredArtifact {
            session_id,
            host_id: HostId::new("devbox"),
            title: "Remote Audit".into(),
            kind: owo_mux_core::DiscoveredArtifactKind::Html,
            source: owo_mux_core::DiscoveredArtifactSource::ArtifactBlock,
            target: DiscoveredArtifactTarget::FilePath("/home/devbox/audit.html".into()),
            dedup_key: "file:/home/devbox/audit.html".into(),
            last_seen_seq: 10,
            is_remote_file: true,
        },
    ];

    let items = build_discovered_artifact_palette_items(&discovered, &local_host, 1);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].category, PaletteCategory::Artifact);
    assert_eq!(items[0].title, "Architecture Overview");
    assert_eq!(items[0].subtitle, "local · /workspace/docs/arch.html");
    assert_eq!(items[0].default_priority, 1);
    assert_eq!(
        items[0].kind,
        PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
            session_id,
            dedup_key: "file:/workspace/docs/arch.html".into(),
        })
    );
    assert_eq!(items[1].title, "Remote Audit");
    assert_eq!(items[1].subtitle, "devbox · /home/devbox/audit.html");
    assert_eq!(items[1].default_priority, 2);

    let ranked = owo_mux_core::rank_palette_items(
        "Architecture Overview",
        &items,
        owo_mux_core::DEFAULT_MAX_PALETTE_RESULTS,
    );
    assert_eq!(ranked.len(), 1);
    assert_eq!(
        ranked[0].item.kind,
        PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
            session_id,
            dedup_key: "file:/workspace/docs/arch.html".into(),
        })
    );
}

#[test]
fn modal_occlusion_hides_both_ambient_and_artifact_hosts_without_losing_state()
-> Result<(), Box<dyn std::error::Error>> {
    let mut ambient = AmbientSliverHost::new(AmbientSliverState::default(), true);
    let mut artifact = ArtifactPanelHost::new();
    artifact.set_visible(true);
    ambient.set_visible(true)?;
    assert!(ambient.should_animate_now());

    ambient.set_occluded(true);
    artifact.set_visible(false);
    assert!(ambient.is_occluded());
    assert!(ambient.is_visible());
    assert!(!ambient.should_animate_now());
    assert!(!artifact.is_visible());

    ambient.set_occluded(false);
    artifact.set_visible(true);
    assert!(!ambient.is_occluded());
    assert!(ambient.is_visible());
    assert!(ambient.should_animate_now());
    assert!(artifact.is_visible());
    Ok(())
}

#[test]
fn artifact_hover_preview_occlusion_gate_blocks_modals_picker_blur_and_hidden_tab() {
    assert!(should_allow_artifact_hover_preview(
        true, false, false, true
    ));
    assert!(!should_allow_artifact_hover_preview(
        false, false, false, true
    ));
    assert!(!should_allow_artifact_hover_preview(
        true, true, false, true
    ));
    assert!(!should_allow_artifact_hover_preview(
        true, false, true, true
    ));
    assert!(!should_allow_artifact_hover_preview(
        true, false, false, false
    ));
}

#[test]
fn floating_picker_key_handler_dismisses_on_escape_blocks_pty_typing_and_passes_cmd_shortcuts() {
    let plain = key_modifiers(false, false, false, false);
    let cmd_only = key_modifiers(true, false, false, false);
    let cmd_shift = key_modifiers(true, false, false, true);
    let shift_only = key_modifiers(false, false, false, true);

    assert_eq!(
        route_floating_picker_key(true, "escape", plain),
        BuddyPickerKeyOutcome::Dismissed
    );
    assert_eq!(
        route_floating_picker_key(false, "escape", plain),
        BuddyPickerKeyOutcome::PassThrough
    );
    assert_eq!(
        route_floating_picker_key(true, "escape", cmd_only),
        BuddyPickerKeyOutcome::PassThrough
    );
    assert_eq!(
        route_floating_picker_key(true, "v", cmd_shift),
        BuddyPickerKeyOutcome::PassThrough
    );
    assert_eq!(
        route_floating_picker_key(true, "escape", shift_only),
        BuddyPickerKeyOutcome::Consumed
    );
    assert_eq!(
        route_floating_picker_key(true, "backspace", plain),
        BuddyPickerKeyOutcome::Consumed
    );
    assert_eq!(
        route_floating_picker_key(true, "a", plain),
        BuddyPickerKeyOutcome::Consumed
    );
}

#[test]
fn condensed_sessions_rail_mode_transitions_overlays_and_persistence_round_trip()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("one".into(), None)?;
    let mut sidebar_mode = SidebarMode::Expanded;

    let condensed_target = sidebar_mode.toggle_condensed();
    assert!(apply_sidebar_mode_transition(
        &mut runtime,
        &mut sidebar_mode,
        condensed_target,
    )?);
    assert_eq!(sidebar_mode, SidebarMode::Condensed);
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    assert_eq!(
        crate::theme::sidebar_width_px(sidebar_mode),
        crate::theme::SIDEBAR_CONDENSED_WIDTH_PX
    );

    let mut sidebar_rename = Some(InlineSidebarRename::for_session(s1, "one"));
    let mut sidebar_context_menu = Some((
        SidebarContextMenuTarget::Session(s1),
        Point::new(px(24.0), px(48.0)),
    ));
    dismiss_sidebar_overlays_for_mode(
        SidebarMode::Condensed,
        &mut sidebar_rename,
        &mut sidebar_context_menu,
    );
    assert!(sidebar_rename.is_none());
    assert!(sidebar_context_menu.is_none());

    assert!(!apply_sidebar_mode_transition(
        &mut runtime,
        &mut sidebar_mode,
        SidebarMode::Condensed,
    )?);
    assert_eq!(sidebar_mode, SidebarMode::Condensed);

    let expanded_target = sidebar_mode.toggle_condensed();
    assert!(apply_sidebar_mode_transition(
        &mut runtime,
        &mut sidebar_mode,
        expanded_target,
    )?);
    assert_eq!(sidebar_mode, SidebarMode::Expanded);
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
    assert_eq!(
        crate::theme::sidebar_width_px(sidebar_mode),
        crate::theme::SIDEBAR_WIDTH_PX
    );

    let mut expanded_rename = Some(InlineSidebarRename::for_session(s1, "one"));
    let mut expanded_context_menu = Some((
        SidebarContextMenuTarget::Session(s1),
        Point::new(px(30.0), px(72.0)),
    ));
    dismiss_sidebar_overlays_for_mode(
        SidebarMode::Expanded,
        &mut expanded_rename,
        &mut expanded_context_menu,
    );
    assert!(expanded_rename.is_some());
    assert!(expanded_context_menu.is_none());

    assert!(!apply_sidebar_mode_transition(
        &mut runtime,
        &mut sidebar_mode,
        SidebarMode::Expanded,
    )?);

    assert_eq!(
        sidebar_mode_for_layout_preset(LayoutPreset::Focus),
        SidebarMode::Expanded
    );
    assert_eq!(
        sidebar_mode_for_layout_preset(LayoutPreset::Default),
        SidebarMode::Expanded
    );
    assert_eq!(
        sidebar_mode_for_layout_preset(LayoutPreset::Review),
        SidebarMode::Expanded
    );

    apply_default_layout_reset(&mut runtime, &mut sidebar_mode)
        .map_err(|err| CoreError::backend("reset layout", err.to_string()))?;
    assert_eq!(sidebar_mode, SidebarMode::Expanded);
    assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));

    let buddies = owo_mux_core::BuddyStateController::new();
    let persisted =
        owo_mux_core::capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None)
            .with_sidebar_mode(SidebarMode::Condensed);
    let encoded = owo_mux_core::serialize_sessions_state(&persisted);
    let decoded = owo_mux_core::parse_sessions_state(&encoded)
        .map_err(|err| CoreError::backend("parse sessions", err.to_string()))?;
    assert_eq!(decoded.sidebar_mode, SidebarMode::Condensed);

    Ok(())
}

#[test]
fn startup_keep_alive_enables_by_default_releases_on_drop_and_surfaces_fault_without_panic()
-> Result<(), CoreError> {
    let sim = owo_mux_core::SimPowerAssertion::new(owo_mux_core::PowerEnvironment::default());
    {
        let mut keep_alive = KeepAliveController::new(sim.clone());
        assert!(!keep_alive.is_enabled());
        assert_eq!(enable_startup_keep_alive(&mut keep_alive), None);
        assert!(keep_alive.is_enabled());
        assert_eq!(sim.active_handle_count()?, 1);
        assert_eq!(sim.acquire_count()?, 1);
    }
    assert_eq!(sim.active_handle_count()?, 0);
    assert_eq!(sim.release_count()?, 1);

    let mut shutdown_keep_alive = KeepAliveController::new(sim.clone());
    assert_eq!(enable_startup_keep_alive(&mut shutdown_keep_alive), None);
    assert_eq!(sim.active_handle_count()?, 1);
    assert!(!shutdown_keep_alive.disable()?.enabled);
    assert!(!shutdown_keep_alive.disable()?.enabled);
    assert_eq!(sim.active_handle_count()?, 0);
    assert_eq!(sim.release_count()?, 2);

    let failing_sim =
        owo_mux_core::SimPowerAssertion::new(owo_mux_core::PowerEnvironment::default());
    failing_sim.fail_next_acquire("IOKit assertion unavailable")?;
    let mut failing_keep_alive = KeepAliveController::new(failing_sim.clone());
    let err = enable_startup_keep_alive(&mut failing_keep_alive);
    assert_eq!(
        err.as_deref(),
        Some("acquire_idle_sleep_assertion: IOKit assertion unavailable")
    );
    assert!(!failing_keep_alive.is_enabled());
    assert_eq!(failing_sim.active_handle_count()?, 0);
    Ok(())
}

#[test]
fn equal_8px_spacing_and_always_visible_side_panels_invariants_hold() -> Result<(), CoreError> {
    assert_eq!(crate::theme::INSET_CANVAS_PADDING_PX, 8.0);
    assert_eq!(crate::theme::INSET_CANVAS_GAP_PX, 8.0);
    assert_eq!(
        crate::theme::RIGHT_DRAWER_DIVIDER_WIDTH_PX,
        crate::theme::INSET_CANVAS_GAP_PX
    );
    assert_eq!(AMBIENT_TERMINAL_TOP_INSET_PX, 0.0);

    let mod_src = include_str!("mod.rs");
    let workspace_idx = mod_src
        .find(".id(\"owo-mux-workspace\")")
        .ok_or_else(|| CoreError::backend("test", "missing owo-mux-workspace"))?;
    let center_idx = mod_src[workspace_idx..]
        .find(".id(\"center-column\")")
        .map(|o| workspace_idx + o)
        .ok_or_else(|| CoreError::backend("test", "missing center-column"))?;
    let workspace_header = &mod_src[workspace_idx..center_idx];
    assert!(
        !workspace_header.contains(".gap("),
        "#owo-mux-workspace must not stack .gap() on top of the 8px resize gutter"
    );
    let center_window = &mod_src[center_idx..(center_idx + 400).min(mod_src.len())];
    assert!(
        center_window.contains(".ml(px(crate::theme::INSET_CANVAS_GAP_PX))"),
        "#center-column must apply 8px left margin for Left<->Center gutter"
    );
    assert!(
        mod_src.contains("bottom-status-bar-placeholder"),
        "Col 2 must always reserve the 26px Row 3 slot when status bar is hidden"
    );
    Ok(())
}

#[test]
fn command_palette_session_meta_omits_needs_input_text_and_keeps_other_statuses() {
    let (attn_sub, attn_kw) = format_command_palette_session_meta(
        "devbox",
        SessionStatus::NeedsAttention,
        Some("/home/devbox/owo-mux"),
    );
    assert_eq!(attn_sub, "devbox · /home/devbox/owo-mux");
    assert!(!attn_sub.to_ascii_lowercase().contains("needs input"));
    assert!(!attn_kw.to_ascii_lowercase().contains("needs input"));

    let (attn_no_cwd, _) =
        format_command_palette_session_meta("local", SessionStatus::NeedsAttention, None);
    assert_eq!(attn_no_cwd, "local");

    let (running_sub, running_kw) = format_command_palette_session_meta(
        "local",
        SessionStatus::Running,
        Some("/workspace/owo-mux"),
    );
    assert_eq!(running_sub, "local · working · /workspace/owo-mux");
    assert_eq!(running_kw, "session local working");

    let (error_sub, error_kw) =
        format_command_palette_session_meta("devbox", SessionStatus::Error, None);
    assert_eq!(error_sub, "devbox · error");
    assert_eq!(error_kw, "session devbox error");
}

#[test]
fn resolve_next_theme_state_preserves_attention_override_and_detects_noops()
-> Result<(), Box<dyn std::error::Error>> {
    let initial_colors = ThemeColors::from_preset(ThemePreset::Midnight);
    assert_eq!(
        resolve_next_theme_state(
            ThemePreset::Midnight,
            None,
            initial_colors,
            Some(ThemePreset::Midnight),
            None,
            None,
        ),
        None
    );

    let updated = resolve_next_theme_state(
        ThemePreset::Midnight,
        None,
        initial_colors,
        None,
        Some(Some(0x22D3EE)),
        None,
    );
    assert_eq!(
        updated,
        Some(ResolvedThemeTransition {
            preset: ThemePreset::Midnight,
            attention_color: Some(0x22D3EE),
            colors: ThemeColors::resolve(ThemePreset::Midnight, Some(0x22D3EE)),
            settings_changed: true,
        })
    );

    let after_preset_switch = resolve_next_theme_state(
        ThemePreset::Midnight,
        Some(0x22D3EE),
        ThemeColors::resolve(ThemePreset::Midnight, Some(0x22D3EE)),
        Some(ThemePreset::MonochromeLight),
        None,
        None,
    );
    assert_eq!(
        after_preset_switch,
        Some(ResolvedThemeTransition {
            preset: ThemePreset::MonochromeLight,
            attention_color: Some(0x22D3EE),
            colors: ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
            settings_changed: true,
        })
    );

    let parsed_args = owo_mux_core::parse_json(r##"{"overrides":{"border_accent":"#123456"}}"##)?;
    let owo_mux_core::ControlCommand::SetTheme { overrides, .. } =
        owo_mux_core::ControlCommand::from_tool_call("set_theme", &parsed_args)?
    else {
        return Err("expected set_theme command".into());
    };
    let overrides_only = resolve_next_theme_state(
        ThemePreset::MonochromeLight,
        Some(0x22D3EE),
        ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
        None,
        None,
        Some(&overrides),
    );
    assert_eq!(
        overrides_only,
        Some(ResolvedThemeTransition {
            preset: ThemePreset::MonochromeLight,
            attention_color: Some(0x22D3EE),
            colors: ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE))
                .with_overrides(&overrides),
            settings_changed: false,
        })
    );

    let preset_and_overrides = resolve_next_theme_state(
        ThemePreset::MonochromeLight,
        Some(0x22D3EE),
        ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
        Some(ThemePreset::TokyoNight),
        None,
        Some(&overrides),
    );
    assert_eq!(
        preset_and_overrides,
        Some(ResolvedThemeTransition {
            preset: ThemePreset::TokyoNight,
            attention_color: Some(0x22D3EE),
            colors: ThemeColors::resolve(ThemePreset::TokyoNight, Some(0x22D3EE))
                .with_overrides(&overrides),
            settings_changed: true,
        })
    );

    let reset_default = resolve_next_theme_state(
        ThemePreset::MonochromeLight,
        Some(0x22D3EE),
        ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
        None,
        Some(None),
        None,
    );
    assert_eq!(
        reset_default,
        Some(ResolvedThemeTransition {
            preset: ThemePreset::MonochromeLight,
            attention_color: None,
            colors: ThemeColors::from_preset(ThemePreset::MonochromeLight),
            settings_changed: true,
        })
    );
    Ok(())
}

#[test]
fn apply_icon_pack_to_all_state_clears_pinned_custom_and_pending_overrides_and_preserves_notes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
    let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
    let s3 = controller.create_session(&HostId::new("local"), "three".into(), None)?;

    let mut buddies = owo_mux_core::BuddyStateController::new();
    buddies.set_species_override(s1, owo_mux_core::BuddySpecies::Wisp);
    buddies.set_custom_sprite(s2, 4, 4, vec![255u8; 4 * 4 * 4])?;
    buddies.set_note(s2, Some("keep note".into()))?;
    buddies.set_icon_override(
        s3,
        owo_mux_core::BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Spark),
    );

    let mut app_settings = AppSettings::default();
    let mut pending_remote = vec![(
        0usize,
        PersistedSession {
            host_id: HostId::new("devbox"),
            title: "Remote".into(),
            user_named: false,
            working_directory: None,
            linked_ticket_id: None,
            buddy_species: Some(owo_mux_core::BuddySpecies::Clack),
            buddy_icon: Some(owo_mux_core::BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Clack)),
            custom_buddy_id: None,
            buddy_note: Some("remote note".into()),
            active: false,
            tmux_pane_id: Some("%4".into()),
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        },
    )];

    assert!(apply_icon_pack_to_all_state(
        &mut buddies,
        &mut app_settings,
        &mut pending_remote,
        IconPackId::Agent,
    ));
    assert_eq!(buddies.active_pack(), IconPackId::Agent);
    assert_eq!(app_settings.icon_pack, IconPackId::Agent);
    assert!(!buddies.has_any_sprite_overrides());
    assert_eq!(buddies.note_override(s2), Some("keep note"));
    assert_eq!(pending_remote[0].1.buddy_icon, None);
    assert_eq!(pending_remote[0].1.buddy_species, None);
    assert_eq!(
        pending_remote[0].1.buddy_note.as_deref(),
        Some("remote note")
    );

    assert!(apply_icon_pack_to_all_state(
        &mut buddies,
        &mut app_settings,
        &mut pending_remote,
        IconPackId::OwOStandard,
    ));
    let projected = buddies.project_buddies(&controller, 0);
    assert_eq!(
        projected[0].icon,
        owo_mux_core::BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Pincer)
    );
    assert_eq!(
        projected[1].icon,
        owo_mux_core::BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::OwoBot)
    );
    assert!(projected[1].custom_sprite.is_none());
    assert_eq!(
        projected[2].icon,
        owo_mux_core::BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Neko)
    );

    assert!(!apply_icon_pack_to_all_state(
        &mut buddies,
        &mut app_settings,
        &mut pending_remote,
        IconPackId::OwOStandard,
    ));

    buddies.set_species_override(s1, owo_mux_core::BuddySpecies::Hex);
    assert!(apply_icon_pack_to_all_state(
        &mut buddies,
        &mut app_settings,
        &mut pending_remote,
        IconPackId::OwOStandard,
    ));
    assert!(!buddies.has_any_sprite_overrides());
    Ok(())
}

#[test]
fn sidebar_drag_escape_key_cancels_only_on_unmodified_escape() -> Result<(), String> {
    let mut drag = SessionDragReorderState::begin(SessionId::new(1), 0, 120.0);
    assert!(drag.is_some());

    for (key, modifiers) in [
        ("a", key_modifiers(false, false, false, false)),
        ("enter", key_modifiers(false, false, false, false)),
        ("escape", key_modifiers(true, false, false, false)),
        ("escape", key_modifiers(false, true, false, false)),
        ("escape", key_modifiers(false, false, true, false)),
        ("escape", key_modifiers(false, false, false, true)),
    ] {
        assert!(
            !handle_sidebar_drag_escape_key(&mut drag, key, modifiers),
            "expected ({key:?}, {modifiers:?}) not to cancel sidebar drag"
        );
        assert!(drag.is_some());
    }

    assert!(handle_sidebar_drag_escape_key(
        &mut drag,
        "escape",
        key_modifiers(false, false, false, false),
    ));
    assert!(drag.is_none());

    assert!(!handle_sidebar_drag_escape_key(
        &mut drag,
        "escape",
        key_modifiers(false, false, false, false),
    ));
    Ok(())
}

#[test]
fn commit_sidebar_drag_drop_reorders_groups_moves_into_folder_and_unfolds_to_root()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("One".into(), None)?;
    let s2 = runtime.spawn_local_session("Two".into(), None)?;
    let s3 = runtime.spawn_local_session("Three".into(), None)?;
    runtime.focus_session(s1)?;

    let spans = vec![
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s1,
                session_index: 0,
                folder_id: None,
            },
            top_y_px: 100.0,
            bottom_y_px: 144.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s2,
                session_index: 1,
                folder_id: None,
            },
            top_y_px: 150.0,
            bottom_y_px: 194.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s3,
                session_index: 2,
                folder_id: None,
            },
            top_y_px: 200.0,
            bottom_y_px: 244.0,
        },
    ];

    let mut live_saved_slots = HashMap::from([(s1, 0usize), (s2, 1usize), (s3, 2usize)]);
    let mut user_reordered = false;

    let mut sub_threshold_drag = SessionDragReorderState::begin(s1, 0, 120.0);
    if let Some(drag) = sub_threshold_drag.as_mut() {
        assert!(!drag.update_pointer(124.5, &spans, 3));
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut sub_threshold_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::NoOp
    );
    assert!(sub_threshold_drag.is_none());
    assert!(!user_reordered);
    assert_eq!(live_saved_slots.len(), 3);

    let mut noop_slot_drag = SessionDragReorderState::begin(s1, 0, 120.0);
    if let Some(drag) = noop_slot_drag.as_mut() {
        assert!(drag.update_pointer(126.0, &spans, 3));
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut noop_slot_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::NoOp
    );
    assert!(noop_slot_drag.is_none());
    assert!(!user_reordered);
    assert_eq!(live_saved_slots.len(), 3);

    let mut closed_session_drag = SessionDragReorderState::begin(SessionId::new(999), 0, 120.0);
    if let Some(drag) = closed_session_drag.as_mut() {
        assert!(drag.update_pointer(240.0, &spans, 3));
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut closed_session_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::NoOp
    );
    assert!(closed_session_drag.is_none());
    assert!(!user_reordered);

    let mut active_drag = SessionDragReorderState::begin(s1, 0, 120.0);
    if let Some(drag) = active_drag.as_mut() {
        assert!(drag.update_pointer(240.0, &spans, 3));
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut active_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::Moved
    );
    assert!(active_drag.is_none());
    assert!(user_reordered);
    assert!(live_saved_slots.is_empty());

    let ordered_ids: Vec<SessionId> = runtime
        .controller()
        .sessions()
        .iter()
        .map(|session| session.id)
        .collect();
    assert_eq!(ordered_ids, vec![s2, s3, s1]);
    assert_eq!(runtime.controller().active_session_id(), Some(s1));

    let reordered_spans = vec![
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s2,
                session_index: 0,
                folder_id: None,
            },
            top_y_px: 100.0,
            bottom_y_px: 144.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s3,
                session_index: 1,
                folder_id: None,
            },
            top_y_px: 150.0,
            bottom_y_px: 194.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s1,
                session_index: 2,
                folder_id: None,
            },
            top_y_px: 200.0,
            bottom_y_px: 244.0,
        },
    ];

    let mut group_drag = SessionDragReorderState::begin(s1, 2, 220.0);
    if let Some(drag) = group_drag.as_mut() {
        assert!(drag.update_pointer(122.0, &reordered_spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::GroupWithSession(s2))
        );
    }
    let outcome = commit_sidebar_drag_drop(
        &mut group_drag,
        &mut runtime,
        &mut live_saved_slots,
        &mut user_reordered,
    )?;
    let SidebarDragCommitOutcome::CreatedFolder(folder_id) = outcome else {
        return Err(format!("expected CreatedFolder outcome, got {outcome:?}").into());
    };
    assert_eq!(
        runtime
            .controller()
            .session(s2)
            .and_then(|s| s.folder_id.as_deref()),
        Some(folder_id.as_str())
    );
    assert_eq!(
        runtime
            .controller()
            .session(s1)
            .and_then(|s| s.folder_id.as_deref()),
        Some(folder_id.as_str())
    );
    assert_eq!(
        runtime
            .controller()
            .session(s3)
            .and_then(|s| s.folder_id.as_deref()),
        None
    );

    runtime.set_folder_collapsed(&folder_id, true)?;
    let collapsed_spans = vec![
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::FolderHeader {
                folder_id: folder_id.clone(),
            },
            top_y_px: 60.0,
            bottom_y_px: 92.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s3,
                session_index: 2,
                folder_id: None,
            },
            top_y_px: 100.0,
            bottom_y_px: 144.0,
        },
    ];
    let mut into_folder_drag = SessionDragReorderState::begin(s3, 2, 120.0);
    if let Some(drag) = into_folder_drag.as_mut() {
        assert!(drag.update_pointer(76.0, &collapsed_spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::IntoFolder(folder_id.clone()))
        );
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut into_folder_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::Moved
    );
    assert_eq!(
        runtime
            .controller()
            .session(s3)
            .and_then(|s| s.folder_id.as_deref()),
        Some(folder_id.as_str())
    );
    assert!(
        runtime
            .controller()
            .folder(&folder_id)
            .is_some_and(|f| !f.collapsed)
    );

    let all_foldered_spans = vec![
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::FolderHeader {
                folder_id: folder_id.clone(),
            },
            top_y_px: 60.0,
            bottom_y_px: 92.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s2,
                session_index: 0,
                folder_id: Some(folder_id.clone()),
            },
            top_y_px: 96.0,
            bottom_y_px: 140.0,
        },
    ];
    let mut unfolder_drag = SessionDragReorderState::begin(s2, 0, 118.0);
    if let Some(drag) = unfolder_drag.as_mut() {
        assert!(drag.update_pointer(210.0, &all_foldered_spans, 3));
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut unfolder_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::Moved
    );
    assert_eq!(
        runtime
            .controller()
            .session(s2)
            .and_then(|s| s.folder_id.as_deref()),
        None
    );
    Ok(())
}

#[test]
fn commit_sidebar_drag_drop_reorders_folders_toggles_sub_threshold_and_suppresses_noops()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("One".into(), None)?;
    let f1 = runtime.create_folder("Alpha")?;
    let f2 = runtime.create_folder("Beta")?;
    let f3 = runtime.create_folder("Gamma")?;
    runtime.set_session_folder(s1, Some(&f1.id))?;

    let spans = vec![
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::FolderHeader {
                folder_id: f1.id.clone(),
            },
            top_y_px: 40.0,
            bottom_y_px: 70.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s1,
                session_index: 0,
                folder_id: Some(f1.id.clone()),
            },
            top_y_px: 74.0,
            bottom_y_px: 114.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::FolderHeader {
                folder_id: f2.id.clone(),
            },
            top_y_px: 118.0,
            bottom_y_px: 148.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::FolderHeader {
                folder_id: f3.id.clone(),
            },
            top_y_px: 152.0,
            bottom_y_px: 182.0,
        },
    ];

    let mut live_saved_slots = HashMap::from([(s1, 0usize)]);
    let mut user_reordered = false;

    let mut sub_threshold_drag = SessionDragReorderState::begin_folder(f1.id.clone(), 0, 55.0);
    if let Some(drag) = sub_threshold_drag.as_mut() {
        assert!(!drag.update_pointer(59.0, &spans, 3));
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut sub_threshold_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::ToggleFolder(f1.id.clone())
    );
    assert!(sub_threshold_drag.is_none());
    assert_eq!(live_saved_slots.len(), 1);

    let mut adjacent_noop_drag = SessionDragReorderState::begin_folder(f1.id.clone(), 0, 55.0);
    if let Some(drag) = adjacent_noop_drag.as_mut() {
        assert!(drag.update_pointer(62.0, &spans, 3));
        assert_eq!(drag.active_drop_target(), None);
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut adjacent_noop_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::NoOp
    );
    assert!(adjacent_noop_drag.is_none());

    let mut move_up_drag = SessionDragReorderState::begin_folder(f3.id.clone(), 2, 167.0);
    if let Some(drag) = move_up_drag.as_mut() {
        assert!(drag.update_pointer(45.0, &spans, 3));
        assert_eq!(
            drag.active_drop_target(),
            Some(&SidebarDropTarget::InsertFolderBefore {
                display_slot: 0,
                folder_slot_index: 0,
            })
        );
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut move_up_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::Moved
    );
    assert_eq!(
        runtime
            .controller()
            .folders()
            .iter()
            .map(|folder| folder.id.as_str())
            .collect::<Vec<_>>(),
        vec![f3.id.as_str(), f1.id.as_str(), f2.id.as_str()]
    );
    assert_eq!(live_saved_slots.len(), 1);

    let mut missing_folder_drag = SessionDragReorderState::begin_folder("folder-999", 0, 55.0);
    if let Some(drag) = missing_folder_drag.as_mut() {
        assert!(drag.update_pointer(175.0, &spans, 3));
    }
    assert_eq!(
        commit_sidebar_drag_drop(
            &mut missing_folder_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?,
        SidebarDragCommitOutcome::NoOp
    );

    let mut escape_drag = SessionDragReorderState::begin_folder(f2.id.clone(), 2, 167.0);
    assert!(handle_sidebar_drag_escape_key(
        &mut escape_drag,
        "escape",
        key_modifiers(false, false, false, false),
    ));
    assert!(escape_drag.is_none());
    Ok(())
}

#[test]
fn sidebar_context_menu_entries_route_background_folder_and_session_targets_with_dynamic_height()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let local_id = HostId::new("local");
    let s1 = controller.create_session(&local_id, "api".into(), None)?;
    let f1 = controller.create_folder("Backend")?;
    let f2 = controller.create_folder("Frontend")?;
    controller.set_folder_collapsed(&f2.id, true)?;

    let agents = AgentRegistry::parse_toml(
        r#"
[agents.mybot]
command = "mybot-cli"
"#,
    )?;
    let installed = HashSet::from(["claude".to_string(), "codex".to_string()]);

    let bg_entries = build_sidebar_context_menu_entries(
        &SidebarContextMenuTarget::PanelBackground,
        &controller,
        &agents,
        "claude",
        &installed,
    );
    assert!(matches!(
        &bg_entries[0],
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateFolder,
            ..
        } if label == "New Folder"
    ));
    assert!(matches!(
        &bg_entries[1],
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
            ..
        } if label == "New Agent (claude)" && profile_id == "claude"
    ));
    assert!(matches!(
        &bg_entries[2],
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateSession,
            ..
        } if label == "New Session (Shell)"
    ));
    assert!(matches!(
        &bg_entries[3],
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::NewBrowser,
            ..
        } if label == "New Browser"
    ));
    for suite in super::coupled_driver::load_active_suites_config().suites {
        let expected = format!("Launch Suite: {}", suite.label);
        assert!(
            bg_entries.iter().any(|entry| matches!(
                entry,
                SidebarContextMenuEntry::Action {
                    label,
                    action: SidebarContextMenuAction::LaunchSuite(slug),
                    ..
                } if label == &expected && slug == &suite.slug
            )),
            "missing `{expected}` in PanelBackground menu"
        );
    }
    for tool in owo_mux_core::OWO_QUICK_OPEN_TOOLS {
        let expected = format!("Open {}", tool.label);
        assert!(
            bg_entries.iter().any(|entry| matches!(
                entry,
                SidebarContextMenuEntry::Action {
                    label,
                    action: SidebarContextMenuAction::OpenUiSurface(surface),
                    ..
                } if label == &expected && *surface == tool.surface
            )),
            "missing `{expected}` in PanelBackground menu"
        );
    }
    assert!(bg_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
            ..
        } if label == "New Agent: codex" && profile_id == "codex"
    )));
    assert!(bg_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
            ..
        } if label == "New Agent: mybot" && profile_id == "mybot"
    )));

    let expanded_folder_entries = build_sidebar_context_menu_entries(
        &SidebarContextMenuTarget::Folder(f1.id.clone()),
        &controller,
        &agents,
        "claude",
        &installed,
    );
    assert!(expanded_folder_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: Some(fid) },
            ..
        } if label == "New Agent in Folder (claude)" && profile_id == "claude" && fid == &f1.id
    )));
    assert!(expanded_folder_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateSessionInFolder(id),
            ..
        } if label == "New Session in Folder" && id == &f1.id
    )));
    assert!(expanded_folder_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::ToggleFolderCollapsed(id),
            ..
        } if label == "Collapse Folder" && id == &f1.id
    )));
    assert!(expanded_folder_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::UngroupFolder(id),
            ..
        } if label == "Delete Folder (Keep Sessions)" && id == &f1.id
    )));

    let collapsed_folder_entries = build_sidebar_context_menu_entries(
        &SidebarContextMenuTarget::Folder(f2.id.clone()),
        &controller,
        &agents,
        "claude",
        &installed,
    );
    assert!(collapsed_folder_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::ToggleFolderCollapsed(id),
            ..
        } if label == "Expand Folder" && id == &f2.id
    )));

    let root_session_entries = build_sidebar_context_menu_entries(
        &SidebarContextMenuTarget::Session(s1),
        &controller,
        &agents,
        "claude",
        &installed,
    );
    assert!(root_session_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            action: SidebarContextMenuAction::MoveSessionToFolder(sid, Some(fid)),
            ..
        } if *sid == s1 && fid == &f1.id
    )));
    assert!(!root_session_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            action: SidebarContextMenuAction::MoveSessionToFolder(_, None),
            ..
        }
    )));

    controller.set_session_folder(s1, Some(&f1.id))?;
    let foldered_session_entries = build_sidebar_context_menu_entries(
        &SidebarContextMenuTarget::Session(s1),
        &controller,
        &agents,
        "claude",
        &installed,
    );
    assert!(!foldered_session_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            action: SidebarContextMenuAction::MoveSessionToFolder(_, Some(fid)),
            ..
        } if fid == &f1.id
    )));
    assert!(foldered_session_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            action: SidebarContextMenuAction::MoveSessionToFolder(sid, Some(fid)),
            ..
        } if *sid == s1 && fid == &f2.id
    )));
    assert!(foldered_session_entries.iter().any(|entry| matches!(
        entry,
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::MoveSessionToFolder(sid, None),
            ..
        } if label == "Remove from Folder" && *sid == s1
    )));
    assert!(
        estimate_sidebar_context_menu_height(&bg_entries)
            > estimate_sidebar_context_menu_height(&foldered_session_entries)
    );
    assert!(
        estimate_sidebar_context_menu_height(&foldered_session_entries)
            > estimate_sidebar_context_menu_height(&expanded_folder_entries)
    );
    Ok(())
}

#[test]
fn resolve_agent_profile_spawn_command_handles_builtins_custom_profiles_and_shell_fallback()
-> Result<(), CoreError> {
    let agents = AgentRegistry::parse_toml(
        r#"
[agents.mybot]
command = "mybot"
skip_permissions_flag = "--yolo"
"#,
    )?;
    let local_host = Host::local(HostId::new("local"), "Local");
    let remote_host = Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox");

    let (claude_id, claude_cmd) = resolve_agent_profile_spawn_command(
        &agents,
        "/opt/homebrew/bin/claude",
        false,
        Some("/work/repo".into()),
        &local_host,
        "/bin/zsh",
    )
    .ok_or_else(|| CoreError::backend("test", "expected claude spawn command"))?;
    assert_eq!(claude_id, "claude");
    assert_eq!(claude_cmd.program.as_deref(), Some("/bin/zsh"));
    assert_eq!(claude_cmd.working_directory.as_deref(), Some("/work/repo"));
    assert!(claude_cmd.args.len() == 3 && claude_cmd.args[0] == "-l" && claude_cmd.args[1] == "-c");
    assert!(claude_cmd.args[2].contains("/opt/homebrew/bin"));
    assert!(claude_cmd.args[2].contains("'claude'"));
    assert!(claude_cmd.args[2].contains("exec '/bin/zsh' -l"));
    assert!(claude_cmd.args[2].contains("'--session-id'"));
    let (_, remote_claude) = resolve_agent_profile_spawn_command(
        &agents,
        "claude",
        false,
        None,
        &remote_host,
        "/bin/zsh",
    )
    .ok_or_else(|| CoreError::backend("test", "expected remote claude spawn command"))?;
    assert!(!format!("{:?}", remote_claude.args).contains("--session-id"));

    let (skip_id, skip_cmd) =
        resolve_agent_profile_spawn_command(&agents, "mybot", true, None, &remote_host, "/bin/zsh")
            .ok_or_else(|| CoreError::backend("test", "expected mybot spawn command"))?;
    assert_eq!(skip_id, "mybot");
    assert_eq!(skip_cmd.program, None);
    assert_eq!(skip_cmd.args.len(), 5);
    assert_eq!(skip_cmd.args[0], "-l");
    assert_eq!(skip_cmd.args[1], "-i");
    assert_eq!(skip_cmd.args[2], "-m");
    assert_eq!(skip_cmd.args[3], "-c");
    assert!(skip_cmd.args[4].contains("'mybot' '--yolo'"));
    assert!(skip_cmd.args[4].contains("exec ${SHELL:-/bin/zsh} -l"));

    let (zsh_id, zsh_cmd) =
        resolve_agent_profile_spawn_command(&agents, "zsh", true, None, &local_host, "/bin/zsh")
            .ok_or_else(|| CoreError::backend("test", "expected zsh spawn command"))?;
    assert_eq!(zsh_id, "zsh");
    assert_eq!(zsh_cmd.program, None);
    assert!(zsh_cmd.args.is_empty());

    assert_eq!(
        resolve_agent_profile_spawn_command(
            &agents,
            "nonexistent",
            false,
            None,
            &local_host,
            "/bin/zsh",
        ),
        None
    );

    let controller = CockpitController::new(local_host);
    let path_default_entries = build_sidebar_context_menu_entries(
        &SidebarContextMenuTarget::PanelBackground,
        &controller,
        &agents,
        "/opt/homebrew/bin/claude",
        &HashSet::new(),
    );
    assert!(matches!(
        &path_default_entries[1],
        SidebarContextMenuEntry::Action {
            label,
            action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
            ..
        } if label == "New Agent (claude)" && profile_id == "claude"
    ));
    Ok(())
}

#[test]
fn restore_startup_sessions_restores_folders_empty_folders_and_agent_profiles_with_fallback()
-> Result<(), CoreError> {
    let local_id = HostId::new("local");
    let multi = MultiHostSessionBackend::new(
        local_id.clone(),
        crate::local_pty::LocalPtySessionBackend::new(),
    );
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id.clone(), "Local"),
        AppSessionBackend::live(multi),
        size,
        AppTerminalBackend::new_live,
    );
    let mut buddies = BuddiesSliverState::new();
    let mut last_error = None;

    let agents = AgentRegistry::parse_toml(
        r#"
[agents.echo_agent]
command = "true"
"#,
    )?;
    let saved_state = PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: local_id.clone(),
                title: "echo_agent #1".into(),
                user_named: false,
                working_directory: Some("/tmp".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: None,
                folder_id: Some("folder-1".into()),
                agent_profile: Some("echo_agent".into()),
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
            PersistedSession {
                host_id: local_id.clone(),
                title: "removed_profile #2".into(),
                user_named: false,
                working_directory: Some("/tmp".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: None,
                folder_id: None,
                agent_profile: Some("removed_agent".into()),
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ],
        folders: vec![
            owo_mux_core::SessionFolder {
                id: "folder-1".into(),
                name: "Agents".into(),
                collapsed: false,
            },
            owo_mux_core::SessionFolder {
                id: "folder-2".into(),
                name: "Empty Folder".into(),
                collapsed: true,
            },
        ],
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };

    let _restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        Some(saved_state),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );

    assert_eq!(last_error, None);
    assert_eq!(runtime.controller().folders().len(), 1);
    assert_eq!(runtime.controller().folders()[0].id, "folder-1");
    assert_eq!(runtime.controller().folders()[0].name, "Agents");
    let sessions = runtime.controller().sessions();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].title, "echo_agent #1");
    assert_eq!(sessions[0].folder_id.as_deref(), Some("folder-1"));
    assert_eq!(sessions[0].agent_profile.as_deref(), Some("echo_agent"));
    assert_eq!(sessions[1].title, "removed_profile #2");
    assert_eq!(sessions[1].folder_id, None);
    assert_eq!(sessions[1].agent_profile.as_deref(), Some("removed_agent"));
    assert_eq!(
        runtime.controller().active_session_id(),
        Some(sessions[0].id)
    );

    for session_id in sessions.iter().map(|s| s.id).collect::<Vec<_>>() {
        let _ = runtime.close_session(session_id);
    }
    Ok(())
}

#[test]
fn restore_startup_sessions_reopens_webview_sessions_without_a_pty_and_refocuses_active()
-> Result<(), CoreError> {
    let local_id = HostId::new("local");
    let multi = MultiHostSessionBackend::new(
        local_id.clone(),
        crate::local_pty::LocalPtySessionBackend::new(),
    );
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id.clone(), "Local"),
        AppSessionBackend::live(multi),
        size,
        AppTerminalBackend::new_live,
    );
    let mut buddies = BuddiesSliverState::new();
    let mut last_error = None;
    let agents = AgentRegistry::parse_toml("")?;
    let webview_entry = |title: &str, target: OwOUiWebViewTarget, active: bool| PersistedSession {
        host_id: local_id.clone(),
        title: title.into(),
        user_named: false,
        working_directory: None,
        linked_ticket_id: None,
        buddy_species: None,
        buddy_icon: None,
        custom_buddy_id: None,
        buddy_note: None,
        active,
        tmux_pane_id: None,
        folder_id: None,
        agent_profile: None,
        webview: Some(target),
        built_in_webview: None,
        is_helper: false,
    };
    let mux = OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?;
    let jobs = OwOUiWebViewTarget::new(OwOUiSurface::Print, Some("jobs"))?;
    let mut shell_entry = webview_entry("zsh #1", mux.clone(), false);
    shell_entry.webview = None;
    shell_entry.working_directory = Some("/tmp".into());
    let saved_state = PersistedSessionsState {
        sessions: vec![
            webview_entry("Settings", mux.clone(), false),
            shell_entry,
            webview_entry("OwO Print · jobs", jobs.clone(), true),
        ],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };

    let _restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        Some(saved_state),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );

    assert_eq!(last_error, None);
    let sessions = runtime.controller().sessions();
    let webviews: Vec<_> = sessions.iter().map(|s| s.webview.clone()).collect();
    assert_eq!(webviews, vec![Some(mux), None, Some(jobs)]);
    assert_eq!(
        runtime.controller().active_session_id(),
        Some(sessions[2].id)
    );

    for session_id in sessions.iter().map(|s| s.id).collect::<Vec<_>>() {
        runtime.close_session(session_id)?;
    }
    Ok(())
}

#[test]
fn commit_sidebar_drag_drop_moving_last_session_out_of_folder_prunes_empty_folder()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("solo".into(), None)?;
    let folder = runtime.create_folder("Prune Me")?;
    runtime.set_session_folder(s1, Some(&folder.id))?;

    let spans = vec![
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::FolderHeader {
                folder_id: folder.id.clone(),
            },
            top_y_px: 100.0,
            bottom_y_px: 128.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: s1,
                session_index: 0,
                folder_id: Some(folder.id.clone()),
            },
            top_y_px: 132.0,
            bottom_y_px: 180.0,
        },
    ];

    let mut drag = SessionDragReorderState::begin(s1, 0, 150.0);
    assert!(
        drag.as_mut()
            .is_some_and(|state| state.update_pointer(240.0, &spans, 1))
    );
    let mut slots = HashMap::from([(s1, 0usize)]);
    let mut reordered = false;
    let outcome = commit_sidebar_drag_drop(&mut drag, &mut runtime, &mut slots, &mut reordered)?;
    assert_eq!(outcome, SidebarDragCommitOutcome::Moved);
    assert!(reordered);
    assert!(slots.is_empty());
    assert_eq!(
        runtime
            .controller()
            .session(s1)
            .and_then(|s| s.folder_id.as_deref()),
        None
    );
    assert!(runtime.controller().folders().is_empty());
    Ok(())
}

#[test]
fn deferred_external_app_activation_fires_only_on_sub_threshold_external_session_click()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let term_id = runtime.spawn_local_session("Terminal".into(), None)?;
    let ext_target = ExternalAppTarget {
        bundle_id: Some("com.example.osrs".into()),
        app_name: Some("OSRS".into()),
        pid: None,
        subtitle: None,
        window_key: None,
        surface: None,
    };
    let ext_id = runtime.register_external_app_session("OSRS".into(), ext_target, None)?;
    let surface_target =
        ExternalAppTarget::from_surface(ExternalAppTarget::parse_surface("print/jobs")?, None)?;
    let surface_id =
        runtime.register_external_app_session("Bambu X1C".into(), surface_target, None)?;

    let spans = vec![
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: term_id,
                session_index: 0,
                folder_id: None,
            },
            top_y_px: 100.0,
            bottom_y_px: 140.0,
        },
        SidebarItemSpan {
            kind: crate::panels::SidebarSpanKind::SessionRow {
                session_id: ext_id,
                session_index: 1,
                folder_id: None,
            },
            top_y_px: 144.0,
            bottom_y_px: 184.0,
        },
    ];

    // Sub-threshold click on a focused External App Session defers activation to mouse-up.
    runtime.focus_session(ext_id)?;
    let mut armed_ext_drag = SessionDragReorderState::begin(ext_id, 1, 160.0);
    assert_eq!(
        deferred_external_app_activation_on_mouse_up(runtime.controller(), armed_ext_drag.as_ref()),
        Some(ext_id)
    );

    // Once pointer crosses the drag threshold, mouse-up commits the drag without activating.
    assert!(
        armed_ext_drag
            .as_mut()
            .is_some_and(|drag| drag.update_pointer(110.0, &spans, 3))
    );
    assert_eq!(
        deferred_external_app_activation_on_mouse_up(runtime.controller(), armed_ext_drag.as_ref()),
        None
    );

    // Terminal sessions, headless built-in surfaces, and folder drags never trigger external activation.
    runtime.focus_session(term_id)?;
    let armed_term_drag = SessionDragReorderState::begin(term_id, 0, 120.0);
    assert_eq!(
        deferred_external_app_activation_on_mouse_up(
            runtime.controller(),
            armed_term_drag.as_ref()
        ),
        None
    );

    runtime.focus_session(surface_id)?;
    let armed_surface_drag = SessionDragReorderState::begin(surface_id, 2, 200.0);
    assert_eq!(
        deferred_external_app_activation_on_mouse_up(
            runtime.controller(),
            armed_surface_drag.as_ref()
        ),
        None
    );

    let folder = runtime.create_folder("Work")?;
    let armed_folder_drag = SessionDragReorderState::begin_folder(&folder.id, 0, 80.0);
    assert_eq!(
        deferred_external_app_activation_on_mouse_up(
            runtime.controller(),
            armed_folder_drag.as_ref()
        ),
        None
    );
    Ok(())
}

#[test]
fn is_sidebar_drag_valid_excludes_hidden_helper_sessions_from_drag_eligibility()
-> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = build_sim_runtime()?;
    let s1 = runtime.spawn_local_session("Main".into(), None)?;
    let helper = runtime.spawn_local_session("OwO Helper".into(), None)?;
    runtime.set_session_helper(helper, true)?;

    // 1 visible session + 1 hidden helper session + 0 folders => NOT draggable.
    assert_eq!(runtime.controller().sessions().len(), 2);
    assert_eq!(count_sidebar_sessions(runtime.controller().sessions()), 1);
    let s1_drag =
        SessionDragReorderState::begin(s1, 0, 120.0).ok_or("expected valid drag state for s1")?;
    let helper_drag = SessionDragReorderState::begin(helper, 1, 160.0)
        .ok_or("expected valid drag state for helper")?;
    assert!(!is_sidebar_drag_valid(runtime.controller(), &s1_drag));
    assert!(!is_sidebar_drag_valid(runtime.controller(), &helper_drag));

    // Adding a folder makes the single visible session draggable, but never the helper session.
    let folder = runtime.create_folder("Alpha")?;
    assert!(is_sidebar_drag_valid(runtime.controller(), &s1_drag));
    assert!(!is_sidebar_drag_valid(runtime.controller(), &helper_drag));

    // Removing the folder and adding a second visible session restores drag eligibility.
    runtime.delete_folder(&folder.id)?;
    let _s2 = runtime.spawn_local_session("Second".into(), None)?;
    assert_eq!(count_sidebar_sessions(runtime.controller().sessions()), 2);
    assert!(is_sidebar_drag_valid(runtime.controller(), &s1_drag));
    assert!(!is_sidebar_drag_valid(runtime.controller(), &helper_drag));
    Ok(())
}

#[test]
fn take_matching_indexed_persisted_remote_preserves_saved_slot_index() {
    let devbox = HostId::new("devbox");
    let mut pending = vec![
        (
            0usize,
            PersistedSession {
                host_id: devbox.clone(),
                title: "Top".into(),
                user_named: false,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: Some("%1".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ),
        (
            3usize,
            PersistedSession {
                host_id: devbox.clone(),
                title: "Bottom".into(),
                user_named: false,
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%4".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ),
    ];

    let matched = take_matching_indexed_persisted_remote(&mut pending, &devbox, "%4");
    assert_eq!(
        matched
            .as_ref()
            .map(|(slot, entry)| (*slot, entry.title.as_str())),
        Some((3, "Bottom"))
    );
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, 0);
    assert_eq!(
        take_matching_indexed_persisted_remote(&mut pending, &devbox, "%4"),
        None
    );
}

#[test]
fn cockpit_right_drawer_layout_widths_match_across_tickets_and_artifact_tabs()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let mut resize = RightPanelResizeState::new();
    let viewport_width = crate::theme::DEFAULT_WINDOW_WIDTH_PX;
    let sidebar_width = crate::theme::SIDEBAR_WIDTH_PX;

    assert_eq!(
        resolve_right_drawer_layout_widths(&resize, None, viewport_width, sidebar_width),
        RightDrawerLayoutWidths {
            open_drawer_width_px: None,
            rendered_panel_width_px: 0.0,
            artifact_right_inset_px: 0.0,
        }
    );

    runtime.select_right_drawer_tab(RightDrawerTab::Tickets)?;
    let tickets_default = resolve_right_drawer_layout_widths(
        &resize,
        runtime.controller().active_right_drawer_tab(),
        viewport_width,
        sidebar_width,
    );
    assert_eq!(
        tickets_default,
        RightDrawerLayoutWidths {
            open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
            rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
            artifact_right_inset_px: 0.0,
        }
    );

    runtime.select_right_drawer_tab(RightDrawerTab::Artifact)?;
    let artifact_default = resolve_right_drawer_layout_widths(
        &resize,
        runtime.controller().active_right_drawer_tab(),
        viewport_width,
        sidebar_width,
    );
    assert_eq!(
        artifact_default,
        RightDrawerLayoutWidths {
            open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
            rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
            artifact_right_inset_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
        }
    );

    assert_eq!(
        resize.handle_divider_mouse_down(
            RightDrawerTab::Tickets,
            1064.0,
            1,
            viewport_width,
            sidebar_width,
        ),
        ResizeDividerMouseDownOutcome::StartedDrag
    );
    assert!(resize.handle_mouse_move(964.0, true, viewport_width, sidebar_width));
    assert!(resize.end_drag());
    let expected_resized = crate::theme::TICKETS_PANEL_WIDTH_PX + 100.0;

    runtime.select_right_drawer_tab(RightDrawerTab::Tickets)?;
    assert_eq!(
        resolve_right_drawer_layout_widths(
            &resize,
            runtime.controller().active_right_drawer_tab(),
            viewport_width,
            sidebar_width,
        ),
        RightDrawerLayoutWidths {
            open_drawer_width_px: Some(expected_resized),
            rendered_panel_width_px: expected_resized,
            artifact_right_inset_px: 0.0,
        }
    );

    runtime.select_right_drawer_tab(RightDrawerTab::Artifact)?;
    assert_eq!(
        resolve_right_drawer_layout_widths(
            &resize,
            runtime.controller().active_right_drawer_tab(),
            viewport_width,
            sidebar_width,
        ),
        RightDrawerLayoutWidths {
            open_drawer_width_px: Some(expected_resized),
            rendered_panel_width_px: expected_resized,
            artifact_right_inset_px: expected_resized,
        }
    );

    assert_eq!(
        resize.handle_divider_mouse_down(
            RightDrawerTab::Artifact,
            964.0,
            2,
            viewport_width,
            sidebar_width,
        ),
        ResizeDividerMouseDownOutcome::ResetToDefault
    );
    assert_eq!(
        resolve_right_drawer_layout_widths(
            &resize,
            runtime.controller().active_right_drawer_tab(),
            viewport_width,
            sidebar_width,
        ),
        RightDrawerLayoutWidths {
            open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
            rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
            artifact_right_inset_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
        }
    );
    runtime.select_right_drawer_tab(RightDrawerTab::Tickets)?;
    assert_eq!(
        resolve_right_drawer_layout_widths(
            &resize,
            runtime.controller().active_right_drawer_tab(),
            viewport_width,
            sidebar_width,
        ),
        RightDrawerLayoutWidths {
            open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
            rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
            artifact_right_inset_px: 0.0,
        }
    );
    Ok(())
}

#[test]
fn docked_helper_zero_hz_dirty_mask() {
    // 0 Hz idle: idle inputs produce NONE; dirty visible Helper repaints RIGHT_DRAWER only.
    assert_eq!(
        route_panel_dirty_mask(FrameDirtyInputs::default()),
        PanelDirtyMask::NONE
    );
    assert_eq!(
        route_panel_dirty_mask(FrameDirtyInputs {
            helper_terminal_dirty: true,
            ..Default::default()
        }),
        PanelDirtyMask::RIGHT_DRAWER
    );
}

#[test]
fn close_button_hold_progress_tick_release_and_cancel_transitions() {
    let target_id = CloseHoldTarget::Session(SessionId::new(7));
    let other_id = CloseHoldTarget::Session(SessionId::new(8));
    let start = Instant::now();
    let hold = CloseButtonHoldState::new(target_id.clone(), start, 1);

    assert_eq!(CLOSE_BUTTON_HOLD_DURATION, Duration::from_millis(600));
    assert!((hold.progress_at(start) - 0.5).abs() < f32::EPSILON);
    assert!((hold.progress_at(start + Duration::from_millis(300)) - 0.75).abs() < 0.001);
    assert!((hold.progress_at(start + Duration::from_millis(600)) - 1.0).abs() < f32::EPSILON);
    assert!((hold.progress_at(start + Duration::from_millis(850)) - 1.0).abs() < f32::EPSILON);
    assert!(!hold.is_complete_at(start + Duration::from_millis(599)));
    assert!(hold.is_complete_at(start + Duration::from_millis(600)));

    // Double-click detection on short clicks triggers "Hold to close" toast once and resets.
    let mut last_short = None;
    assert!(!record_close_button_short_click(
        &mut last_short,
        target_id.clone(),
        start
    ));
    assert!(record_close_button_short_click(
        &mut last_short,
        target_id.clone(),
        start + Duration::from_millis(300)
    ));
    assert!(!record_close_button_short_click(
        &mut last_short,
        target_id.clone(),
        start + Duration::from_millis(400)
    ));
    assert!(!record_close_button_short_click(
        &mut last_short,
        other_id.clone(),
        start + Duration::from_millis(500)
    ));
    assert!(!record_close_button_short_click(
        &mut last_short,
        other_id.clone(),
        start + Duration::from_millis(1200)
    ));

    // Tick transitions: idle, stale generation, holding, blocked (blur/modal), missing target, completion.
    let mut active: Option<CloseButtonHoldState> = None;
    assert_eq!(
        tick_close_button_hold(&mut active, 1, true, |_| true, start),
        CloseButtonHoldTick::Idle
    );

    active = Some(hold.clone());
    assert_eq!(
        tick_close_button_hold(
            &mut active,
            99,
            true,
            |_| true,
            start + Duration::from_millis(500)
        ),
        CloseButtonHoldTick::Idle
    );
    assert_eq!(active, Some(hold.clone()));

    assert_eq!(
        tick_close_button_hold(
            &mut active,
            1,
            true,
            |target| *target == target_id,
            start + Duration::from_millis(150)
        ),
        CloseButtonHoldTick::Holding
    );
    assert_eq!(active, Some(hold.clone()));

    assert_eq!(
        tick_close_button_hold(
            &mut active,
            1,
            false,
            |target| *target == target_id,
            start + Duration::from_millis(450)
        ),
        CloseButtonHoldTick::Cancelled
    );
    assert!(active.is_none());

    active = Some(hold.clone());
    assert_eq!(
        tick_close_button_hold(
            &mut active,
            1,
            true,
            |_| false,
            start + Duration::from_millis(200)
        ),
        CloseButtonHoldTick::Cancelled
    );
    assert!(active.is_none());

    active = Some(hold.clone());
    assert_eq!(
        tick_close_button_hold(
            &mut active,
            1,
            true,
            |target| *target == target_id,
            start + Duration::from_millis(600)
        ),
        CloseButtonHoldTick::Complete(target_id.clone())
    );
    assert!(active.is_none());

    // Release transitions: ignored when empty/mismatched, short click < 600ms, completed >= 600ms.
    assert_eq!(
        release_close_button_hold(&mut active, &target_id, start),
        CloseButtonHoldRelease::Ignored
    );

    active = Some(hold.clone());
    assert_eq!(
        release_close_button_hold(&mut active, &other_id, start + Duration::from_millis(100)),
        CloseButtonHoldRelease::Ignored
    );
    assert_eq!(active, Some(hold.clone()));

    assert_eq!(
        release_close_button_hold(&mut active, &target_id, start + Duration::from_millis(120)),
        CloseButtonHoldRelease::ShortClick(target_id.clone())
    );
    assert!(active.is_none());

    active = Some(hold.clone());
    assert_eq!(
        release_close_button_hold(&mut active, &target_id, start + Duration::from_millis(600)),
        CloseButtonHoldRelease::Completed(target_id.clone())
    );
    assert!(active.is_none());

    // Cancel transitions: empty, targeted mismatch, targeted match, unconditional.
    assert!(!cancel_close_button_hold(&mut active, None));
    active = Some(hold.clone());
    assert!(!cancel_close_button_hold(&mut active, Some(&other_id)));
    assert_eq!(active, Some(hold.clone()));
    assert!(cancel_close_button_hold(&mut active, Some(&target_id)));
    assert!(active.is_none());
    active = Some(hold);
    assert!(cancel_close_button_hold(&mut active, None));
    assert!(active.is_none());
}

#[test]
fn close_button_hold_folder_target_transitions_and_double_click() {
    let folder_a = CloseHoldTarget::Folder("folder-1".into());
    let folder_b = CloseHoldTarget::Folder("folder-2".into());
    let session_target = CloseHoldTarget::Session(SessionId::new(1));
    let start = Instant::now();
    let hold = CloseButtonHoldState::new(folder_a.clone(), start, 3);

    // Folder double-click detection is isolated from other folders and session targets.
    let mut last_short = None;
    assert!(!record_close_button_short_click(
        &mut last_short,
        folder_a.clone(),
        start
    ));
    assert!(!record_close_button_short_click(
        &mut last_short,
        session_target.clone(),
        start + Duration::from_millis(100)
    ));
    assert!(!record_close_button_short_click(
        &mut last_short,
        folder_a.clone(),
        start + Duration::from_millis(200)
    ));
    assert!(record_close_button_short_click(
        &mut last_short,
        folder_a.clone(),
        start + Duration::from_millis(450)
    ));
    // Resets after double-click so a third quick click does not spam.
    assert!(!record_close_button_short_click(
        &mut last_short,
        folder_a.clone(),
        start + Duration::from_millis(550)
    ));

    // Tick & release transitions for folder target.
    let mut active = Some(hold.clone());
    assert_eq!(
        tick_close_button_hold(
            &mut active,
            3,
            true,
            |target| *target == folder_a,
            start + Duration::from_millis(200)
        ),
        CloseButtonHoldTick::Holding
    );
    assert_eq!(
        release_close_button_hold(&mut active, &folder_b, start + Duration::from_millis(250)),
        CloseButtonHoldRelease::Ignored
    );
    assert_eq!(
        release_close_button_hold(&mut active, &folder_a, start + Duration::from_millis(250)),
        CloseButtonHoldRelease::ShortClick(folder_a.clone())
    );
    assert!(active.is_none());

    active = Some(hold.clone());
    assert_eq!(
        tick_close_button_hold(
            &mut active,
            3,
            true,
            |target| *target == folder_a,
            start + Duration::from_millis(600)
        ),
        CloseButtonHoldTick::Complete(folder_a.clone())
    );
    assert!(active.is_none());

    active = Some(hold);
    assert!(!cancel_close_button_hold(&mut active, Some(&folder_b)));
    assert!(cancel_close_button_hold(&mut active, Some(&folder_a)));
    assert!(active.is_none());
}

#[test]
fn compute_sessions_cwd_hash_detects_session_title_changes_for_debounced_persistence()
-> Result<(), CoreError> {
    let local_id = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local_id.clone(), "Local"));
    let session_id = controller.create_session(&local_id, "zsh".into(), None)?;

    let initial_hash = compute_sessions_cwd_hash(&controller, |_| false);
    controller.set_session_title(session_id, "zsh".into())?;
    assert_eq!(
        compute_sessions_cwd_hash(&controller, |_| false),
        initial_hash
    );

    controller.set_session_title(session_id, "Auth Refactor".into())?;
    let renamed_hash = compute_sessions_cwd_hash(&controller, |_| false);
    assert_ne!(renamed_hash, initial_hash);

    let bound_hash = compute_sessions_cwd_hash(&controller, |id| id == session_id);
    assert_ne!(
        bound_hash, renamed_hash,
        "a pane binding after spawn must re-save"
    );
    Ok(())
}

#[test]
fn cached_host_usage_detects_idle_stale_transition_and_throttles_offline_errors() {
    use owo_mux_core::AgentUsageMetrics;

    let mut cache: BTreeMap<(HostId, QuotaProvider), CachedHostUsage> = BTreeMap::new();
    let key = (HostId::new("devbox"), QuotaProvider::Claude);
    let t0 = Instant::now();
    let sample = UsageCacheState::Available(AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 32.0,
        five_hour_reset: "3h36m".into(),
        seven_day_percent: 5.0,
        seven_day_reset: "6d8h".into(),
        pace_percent: 4,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    });

    assert!(CachedHostUsage::record_success(
        &mut cache,
        key.clone(),
        sample.clone(),
        1_295,
        t0,
    ));
    assert!(!cache[&key].last_notified_stale);

    let t1 = t0 + Duration::from_secs(10);
    assert!(CachedHostUsage::record_success(
        &mut cache,
        key.clone(),
        sample.clone(),
        1_305,
        t1,
    ));
    assert!(cache[&key].last_notified_stale);

    let t2 = t1 + Duration::from_secs(10);
    assert!(!CachedHostUsage::record_success(
        &mut cache,
        key.clone(),
        sample.clone(),
        1_315,
        t2,
    ));

    let mut offline_cache: BTreeMap<(HostId, QuotaProvider), CachedHostUsage> = BTreeMap::new();
    assert!(CachedHostUsage::record_success(
        &mut offline_cache,
        key.clone(),
        sample.clone(),
        1_295,
        t0,
    ));
    let (changed_offline, first_log) = CachedHostUsage::record_failure(
        &mut offline_cache,
        key.clone(),
        "ssh timed out".into(),
        1_305,
        t1,
    );
    assert!(changed_offline);
    assert_eq!(first_log.as_deref(), Some("ssh timed out"));
    assert_eq!(
        offline_cache[&key].payload,
        CachedQuotaPayload::Single(sample)
    );
    assert!(offline_cache[&key].last_notified_stale);

    let (changed_again, dup_log) = CachedHostUsage::record_failure(
        &mut offline_cache,
        key.clone(),
        "ssh timed out".into(),
        1_315,
        t1 + Duration::from_secs(2),
    );
    assert!(!changed_again);
    assert!(dup_log.is_none());

    let delay = offline_cache[&key].remaining_throttle_delay(
        Duration::from_millis(STATUS_BAR_USAGE_REFRESH_INTERVAL_MS),
        t1 + Duration::from_secs(3),
    );
    assert_eq!(delay, Some(Duration::from_secs(9)));
}

#[test]
fn unfocused_local_agent_context_scheduler_paces_and_caps_round_robin_batches() {
    let base = Instant::now();
    let now = base + Duration::from_secs(60);
    let interval = Duration::from_secs(30);
    let probe = |cwd: &str| AgentProbeTarget {
        agent: DetectedAgentKind::Codex,
        cwd: cwd.to_string(),
        owo_session_id: None,
        pane_pid: None,
        tmux_pane_id: None,
    };
    let candidates = vec![
        (SessionId::new(1), probe("/repo/a")),
        (SessionId::new(2), probe("/repo/b")),
        (SessionId::new(3), probe("/repo/c")),
        (SessionId::new(4), probe("/repo/d")),
        (SessionId::new(5), probe("/repo/e")),
    ];
    let mut last_polled = HashMap::new();
    last_polled.insert(SessionId::new(1), base + Duration::from_secs(50));
    last_polled.insert(SessionId::new(2), base + Duration::from_secs(15));
    last_polled.insert(SessionId::new(4), base + Duration::from_secs(25));

    let first_batch = select_due_unfocused_local_agent_targets(
        candidates.clone(),
        &last_polled,
        now,
        interval,
        3,
    );
    let first_ids: Vec<SessionId> = first_batch.iter().map(|(id, _)| *id).collect();
    // Unpolled sessions (3, 5) go first, followed by oldest stale session (2); fresh session (1) skipped.
    assert_eq!(
        first_ids,
        vec![SessionId::new(3), SessionId::new(5), SessionId::new(2)]
    );

    for id in first_ids {
        last_polled.insert(id, now);
    }
    let second_batch = select_due_unfocused_local_agent_targets(
        candidates.clone(),
        &last_polled,
        now + Duration::from_secs(12),
        interval,
        3,
    );
    let second_ids: Vec<SessionId> = second_batch.iter().map(|(id, _)| *id).collect();
    // Remaining stale session (4) is picked up next; recently polled (1, 2, 3, 5) are skipped.
    assert_eq!(second_ids, vec![SessionId::new(4)]);

    last_polled.insert(SessionId::new(4), now + Duration::from_secs(12));
    let empty_batch = select_due_unfocused_local_agent_targets(
        candidates,
        &last_polled,
        now + Duration::from_secs(12),
        interval,
        3,
    );
    assert!(empty_batch.is_empty());
}

#[test]
fn in_place_agent_detection_and_local_claude_hook_polling_guards() {
    let host = HostId::new("local");
    let sid = SessionId::new(1);

    // In-place Shell -> agent transition without cwd change: task not yet running -> must sync.
    assert!(status_bar_poll_target_changed(
        true,
        false,
        (None, None, None),
        Some((&host, QuotaProvider::Claude, Some(sid))),
    ));
    // Running task with Shell (None, None) transitions in-place to Claude -> target changed -> must sync.
    assert!(status_bar_poll_target_changed(
        true,
        true,
        (Some(&host), Some(QuotaProvider::None), None),
        Some((&host, QuotaProvider::Claude, Some(sid))),
    ));
    // Subsequent chrome_dirty ticks (e.g. spinner OSC titles) with unchanged target -> must NOT cancel in-flight probe.
    assert!(!status_bar_poll_target_changed(
        true,
        true,
        (Some(&host), Some(QuotaProvider::Claude), Some(sid)),
        Some((&host, QuotaProvider::Claude, Some(sid))),
    ));
    // Polling no longer needed while task is running -> must sync to stop task.
    assert!(status_bar_poll_target_changed(
        false,
        true,
        (Some(&host), Some(QuotaProvider::Claude), Some(sid)),
        None,
    ));
    assert!(!status_bar_poll_target_changed(
        false,
        false,
        (None, None, None),
        None,
    ));

    // Local Claude polls plan usage when hook/structured target is present even without usage.txt/usage.toml.
    assert!(should_poll_plan_usage_for_provider(
        true,
        true,
        true,
        QuotaProvider::Claude,
        false,
        true
    ));
    assert!(should_poll_plan_usage_for_provider(
        true,
        true,
        true,
        QuotaProvider::Claude,
        true,
        false
    ));
    assert!(!should_poll_plan_usage_for_provider(
        true,
        true,
        true,
        QuotaProvider::Claude,
        false,
        false
    ));
    // Remote Claude, Antigravity, and Codex continue to poll normally; None never polls.
    assert!(should_poll_plan_usage_for_provider(
        true,
        true,
        false,
        QuotaProvider::Claude,
        false,
        false
    ));
    assert!(should_poll_plan_usage_for_provider(
        true,
        true,
        true,
        QuotaProvider::Antigravity,
        false,
        false
    ));
    assert!(!should_poll_plan_usage_for_provider(
        true,
        true,
        true,
        QuotaProvider::None,
        true,
        true
    ));
}

#[test]
fn status_bar_quota_cache_isolates_providers_and_selects_active_agy_model_pool() {
    use owo_mux_core::{AgentUsageMetrics, AgyQuotaPool, AgyQuotaPoolKind, QuotaWindowState};

    let mut cache: BTreeMap<(HostId, QuotaProvider), CachedHostUsage> = BTreeMap::new();
    let host = HostId::new("local");
    let now = Instant::now();

    let claude_usage = AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 22.0,
        five_hour_reset: "3h".into(),
        seven_day_percent: 18.0,
        seven_day_reset: "5d".into(),
        pace_percent: 8,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    };
    let gem_usage = AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 0.0,
        five_hour_reset: String::new(),
        seven_day_percent: 100.0,
        seven_day_reset: "3d".into(),
        pace_percent: -52,
        five_hour_disabled: true,
        five_hour_unavailable: false,
    };
    let third_party_usage = AgentUsageMetrics {
        epoch_secs: 1_000,
        five_hour_percent: 0.0,
        five_hour_reset: String::new(),
        seven_day_percent: 4.0,
        seven_day_reset: "6d".into(),
        pace_percent: 12,
        five_hour_disabled: false,
        five_hour_unavailable: false,
    };
    let agy_snapshot = AgyQuotaSnapshot {
        epoch_secs: 1_000,
        pools: vec![
            AgyQuotaPool {
                kind: AgyQuotaPoolKind::Gemini,
                name: "Gemini Models".into(),
                five_hour_state: QuotaWindowState::Disabled,
                seven_day_state: QuotaWindowState::Active(100),
                usage: gem_usage.clone(),
                has_real_reset: true,
            },
            AgyQuotaPool {
                kind: AgyQuotaPoolKind::ThirdParty,
                name: "Claude and GPT models".into(),
                five_hour_state: QuotaWindowState::Active(0),
                seven_day_state: QuotaWindowState::Active(4),
                usage: third_party_usage.clone(),
                has_real_reset: true,
            },
        ],
    };

    assert!(CachedHostUsage::record_success(
        &mut cache,
        (host.clone(), QuotaProvider::Claude),
        UsageCacheState::Available(claude_usage.clone()),
        1_010,
        now,
    ));
    assert!(CachedHostUsage::record_agy_success(
        &mut cache,
        host.clone(),
        Some(agy_snapshot),
        1_010,
        now,
    ));

    let (claude_state, _, claude_badge) =
        resolve_status_bar_quota(&cache, &host, QuotaProvider::Claude, None, 1_010);
    assert_eq!(claude_state, UsageCacheState::Available(claude_usage));
    assert_eq!(claude_badge, None);

    let (agy_gem_state, _, agy_gem_badge) = resolve_status_bar_quota(
        &cache,
        &host,
        QuotaProvider::Antigravity,
        Some("Gemini 4 Neon·high"),
        1_010,
    );
    assert_eq!(agy_gem_state, UsageCacheState::Available(gem_usage));
    assert_eq!(agy_gem_badge, Some("Gem"));

    let (agy_3p_state, _, agy_3p_badge) = resolve_status_bar_quota(
        &cache,
        &host,
        QuotaProvider::Antigravity,
        Some("Claude Opus 5.5·high"),
        1_010,
    );
    assert_eq!(agy_3p_state, UsageCacheState::Available(third_party_usage));
    assert_eq!(agy_3p_badge, Some("3P"));

    let (codex_state, _, codex_badge) =
        resolve_status_bar_quota(&cache, &host, QuotaProvider::Codex, None, 1_010);
    assert_eq!(codex_state, UsageCacheState::Missing);
    assert_eq!(codex_badge, None);

    let (shell_state, _, shell_badge) =
        resolve_status_bar_quota(&cache, &host, QuotaProvider::None, None, 1_010);
    assert_eq!(shell_state, UsageCacheState::Missing);
    assert_eq!(shell_badge, None);
}

#[test]
fn route_panel_dirty_mask_isolates_terminal_ambient_buddy_status_bar_and_drawer_frames() {
    let idle = route_panel_dirty_mask(FrameDirtyInputs::default());
    assert!(idle.is_empty());

    let terminal_only = route_panel_dirty_mask(FrameDirtyInputs {
        active_terminal_dirty: true,
        ..Default::default()
    });
    assert_eq!(terminal_only, PanelDirtyMask::TERMINAL);
    assert!(!terminal_only.contains(PanelDirtyMask::SIDEBAR));
    assert!(!terminal_only.contains(PanelDirtyMask::AMBIENT));
    assert!(!terminal_only.contains(PanelDirtyMask::RIGHT_DRAWER));
    assert!(!terminal_only.contains(PanelDirtyMask::STATUS_BAR));
    assert!(!terminal_only.contains(PanelDirtyMask::SHELL_CHROME));

    let ambient_only = route_panel_dirty_mask(FrameDirtyInputs {
        ambient_tick_changed: true,
        ..Default::default()
    });
    assert_eq!(ambient_only, PanelDirtyMask::AMBIENT);
    assert!(!ambient_only.contains(PanelDirtyMask::TERMINAL));
    assert!(!ambient_only.contains(PanelDirtyMask::SIDEBAR));

    let buddy_sidebar_only = route_panel_dirty_mask(FrameDirtyInputs {
        buddy_tick_changed: true,
        buddy_overlay_visible: false,
        ..Default::default()
    });
    assert_eq!(buddy_sidebar_only, PanelDirtyMask::SIDEBAR);
    assert!(!buddy_sidebar_only.contains(PanelDirtyMask::TERMINAL));
    assert!(!buddy_sidebar_only.contains(PanelDirtyMask::SHELL_CHROME));

    let breathing_sidebar_only = route_panel_dirty_mask(FrameDirtyInputs {
        sidebar_breathing_tick_changed: true,
        ..Default::default()
    });
    assert_eq!(breathing_sidebar_only, PanelDirtyMask::SIDEBAR);
    assert!(!breathing_sidebar_only.contains(PanelDirtyMask::TERMINAL));
    assert!(!breathing_sidebar_only.contains(PanelDirtyMask::RIGHT_DRAWER));
    assert!(!breathing_sidebar_only.contains(PanelDirtyMask::SHELL_CHROME));

    let breathing_status_bar_only = route_panel_dirty_mask(FrameDirtyInputs {
        status_bar_breathing_tick_changed: true,
        ..Default::default()
    });
    assert_eq!(breathing_status_bar_only, PanelDirtyMask::STATUS_BAR);
    assert!(!breathing_status_bar_only.contains(PanelDirtyMask::TERMINAL));
    assert!(!breathing_status_bar_only.contains(PanelDirtyMask::SIDEBAR));
    assert!(!breathing_status_bar_only.contains(PanelDirtyMask::RIGHT_DRAWER));
    assert!(!breathing_status_bar_only.contains(PanelDirtyMask::SHELL_CHROME));

    let buddy_with_overlay = route_panel_dirty_mask(FrameDirtyInputs {
        buddy_tick_changed: true,
        buddy_overlay_visible: true,
        ..Default::default()
    });
    assert_eq!(
        buddy_with_overlay,
        PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME)
    );
    assert!(!buddy_with_overlay.contains(PanelDirtyMask::TERMINAL));
    assert!(!buddy_with_overlay.contains(PanelDirtyMask::AMBIENT));

    let chrome_only = route_panel_dirty_mask(FrameDirtyInputs {
        chrome_dirty: true,
        ..Default::default()
    });
    assert_eq!(
        chrome_only,
        PanelDirtyMask::SIDEBAR
            .union(PanelDirtyMask::RIGHT_DRAWER)
            .union(PanelDirtyMask::STATUS_BAR)
    );
    assert!(!chrome_only.contains(PanelDirtyMask::TERMINAL));
    assert!(!chrome_only.contains(PanelDirtyMask::AMBIENT));

    let status_only = route_panel_dirty_mask(FrameDirtyInputs {
        status_bar_changed: true,
        ..Default::default()
    });
    assert_eq!(status_only, PanelDirtyMask::STATUS_BAR);
    assert!(!status_only.contains(PanelDirtyMask::TERMINAL));

    let drawer_only = route_panel_dirty_mask(FrameDirtyInputs {
        artifact_reload_changed: true,
        ..Default::default()
    });
    assert_eq!(drawer_only, PanelDirtyMask::RIGHT_DRAWER);
    assert!(!drawer_only.contains(PanelDirtyMask::TERMINAL));

    let toast_only = route_panel_dirty_mask(FrameDirtyInputs {
        toast_changed: true,
        ..Default::default()
    });
    assert_eq!(toast_only, PanelDirtyMask::SHELL_CHROME);
    assert!(!toast_only.contains(PanelDirtyMask::TERMINAL));
    assert!(!toast_only.contains(PanelDirtyMask::SIDEBAR));
    assert!(!toast_only.contains(PanelDirtyMask::AMBIENT));
}

#[test]
fn resolve_buddy_character_by_id_finds_standalone_and_local_pack_characters()
-> Result<(), Box<dyn std::error::Error>> {
    let grid = owo_mux_core::CustomSpriteGrid::new(2, 2, vec![255u8; 16])?;
    let standalone = Arc::new(CustomBuddyCharacter::new(
        "pixel_fox".into(),
        "Pixel Fox".into(),
        vec![grid.clone()],
        vec![grid.clone()],
        vec![grid.clone()],
        vec![grid.clone()],
    ));
    let pack_char = Arc::new(CustomBuddyCharacter::new(
        "pack:retro-pack:demo-pal".into(),
        "Demo Pal".into(),
        vec![grid.clone()],
        vec![grid.clone()],
        vec![grid.clone()],
        vec![grid],
    ));
    let mut custom = BTreeMap::new();
    custom.insert("pixel_fox".to_string(), Arc::clone(&standalone));
    let packs = vec![Arc::new(LocalBuddyPack::new(
        "retro-pack".into(),
        "Retro Pack".into(),
        None,
        true,
        vec![Arc::clone(&pack_char)],
    ))];

    assert_eq!(
        resolve_buddy_character_by_id(&custom, &packs, "pixel_fox"),
        Some(standalone)
    );
    assert_eq!(
        resolve_buddy_character_by_id(&custom, &packs, "pack:retro-pack:demo-pal"),
        Some(pack_char)
    );
    assert_eq!(
        resolve_buddy_character_by_id(&custom, &packs, "pack:retro-pack:missing"),
        None
    );
    Ok(())
}

#[test]
fn cursor_blink_gating_is_strictly_zero_hz_when_off_unfocused_inactive_or_hidden() {
    let mut cursor = TerminalCursor::new(0, 0, true);
    cursor.blinking = false;
    assert!(!should_blink_terminal_cursor(
        true,
        true,
        Some(cursor),
        None
    ));
    assert!(!should_blink_terminal_cursor(
        true,
        true,
        Some(cursor),
        Some(false)
    ));
    assert!(should_blink_terminal_cursor(
        true,
        true,
        Some(cursor),
        Some(true)
    ));
    assert!(!should_blink_terminal_cursor(
        false,
        true,
        Some(cursor),
        Some(true)
    ));
    assert!(!should_blink_terminal_cursor(
        true,
        false,
        Some(cursor),
        Some(true)
    ));
    assert!(!should_blink_terminal_cursor(true, true, None, Some(true)));

    cursor.blinking = true;
    assert!(should_blink_terminal_cursor(true, true, Some(cursor), None));
    assert!(!should_blink_terminal_cursor(
        true,
        true,
        Some(cursor),
        Some(false)
    ));

    cursor.visible = false;
    assert!(!should_blink_terminal_cursor(
        true,
        true,
        Some(cursor),
        Some(true)
    ));

    let mut legacy = AppSettings {
        terminal_font_size_px: 18,
        ..AppSettings::default()
    };
    sync_app_settings_terminal_font_size(&mut legacy);
    assert_eq!(legacy.terminal_font_size_px, 18);
    assert_eq!(legacy.terminal.font_size_px, 18);
}

#[test]
fn local_artifact_reconcile_prunes_missing_restores_recreated_and_caps_missing_archive()
-> Result<(), Box<dyn std::error::Error>> {
    let size = TerminalSize::new(120, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        size,
        |sz| Ok(SimTerminalBackend::new(sz)),
    );
    let temp_dir = std::env::temp_dir().join(format!(
        "owo-mux-local-reconcile-test-{}",
        std::process::id()
    ));
    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir)?;
    let _cleanup = CleanupDir(temp_dir.clone());

    let file_a = temp_dir.join("alpha.html");
    let file_b = temp_dir.join("beta.html");
    std::fs::write(&file_a, b"<html>alpha</html>")?;
    std::fs::write(&file_b, b"<html>beta</html>")?;

    let s1 = runtime.spawn_local_session(
        "local-agent".into(),
        Some(temp_dir.to_string_lossy().into_owned()),
    )?;
    runtime.focus_session(s1)?;
    runtime.session_backend_mut().push_output(
        s1,
        format!(
            "One {}\r\nTwo {}\r\n",
            file_a.to_string_lossy(),
            file_b.to_string_lossy()
        )
        .into_bytes(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    assert_eq!(runtime.session_artifacts(s1).len(), 2);

    let initial = reconcile_local_session_artifacts(&mut runtime, s1);
    assert!(initial.pruned.is_empty());
    assert_eq!(initial.restored_count, 0);

    std::fs::remove_file(&file_a)?;
    let after_delete = reconcile_local_session_artifacts(&mut runtime, s1);
    assert_eq!(after_delete.pruned.len(), 1);
    assert_eq!(after_delete.pruned[0].title, "alpha");
    assert_eq!(after_delete.restored_count, 0);
    assert_eq!(runtime.session_artifacts(s1).len(), 1);
    assert_eq!(runtime.session_artifacts(s1)[0].title, "beta");
    assert_eq!(runtime.missing_session_artifacts(s1).len(), 1);

    std::fs::write(&file_a, b"<html>alpha restored</html>")?;
    let after_recreate = reconcile_local_session_artifacts(&mut runtime, s1);
    assert!(after_recreate.pruned.is_empty());
    assert_eq!(after_recreate.restored_count, 1);
    assert_eq!(runtime.session_artifacts(s1).len(), 2);
    assert!(runtime.missing_session_artifacts(s1).is_empty());
    assert_eq!(runtime.session_artifacts(s1)[0].title, "beta");
    assert_eq!(runtime.session_artifacts(s1)[1].title, "alpha");

    assert_eq!(
        check_local_artifact_existence("./relative-without-cwd.html", None),
        LocalArtifactExistence::Unknown
    );

    let s2 = runtime.spawn_local_session("cap-session".into(), None)?;
    for idx in 0..(owo_mux_core::MAX_ARTIFACTS_PER_SESSION + 5) {
        let missing_path = temp_dir.join(format!("missing-{idx}.html"));
        runtime.session_backend_mut().push_output(
            s2,
            format!("Missing {}\r\n", missing_path.to_string_lossy()).into_bytes(),
        )?;
        runtime.pump_events_detailed_at(200 + (idx as u64) * 10)?;
        let outcome = reconcile_local_session_artifacts(&mut runtime, s2);
        assert_eq!(outcome.pruned.len(), 1);
    }
    assert_eq!(runtime.session_artifacts(s2), &[]);
    assert_eq!(
        runtime.missing_session_artifacts(s2).len(),
        owo_mux_core::MAX_ARTIFACTS_PER_SESSION
    );

    Ok(())
}

#[test]
fn build_addon_lifecycle_process_disables_homebrew_auto_update_only_for_brew() {
    let brew_cmd = build_addon_lifecycle_process(
        Path::new("/opt/homebrew/bin/brew"),
        "brew",
        &["install", "--cask", "owo-workshop/tap/owo-speak"],
    );
    let brew_envs: Vec<(String, Option<String>)> = brew_cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert!(brew_envs.contains(&("HOMEBREW_NO_AUTO_UPDATE".to_string(), Some("1".to_string()))));
    assert!(brew_envs.contains(&("HOMEBREW_NO_ENV_HINTS".to_string(), Some("1".to_string()))));

    let owo_cmd = build_addon_lifecycle_process(
        Path::new("/opt/homebrew/bin/owo"),
        "owo",
        &["install", "speak"],
    );
    assert_eq!(owo_cmd.get_envs().count(), 0);
}

#[test]
fn resolve_daily_audit_target_requires_detected_configured_tickets_repo() -> Result<(), CoreError> {
    let host_id = HostId::new("local");
    let slug = RepoSlug::parse("acme/widget")?;

    assert_eq!(
        resolve_daily_audit_target(false, &host_id, Some("/workspace/foo"), None, false),
        None
    );
    assert_eq!(
        resolve_daily_audit_target(false, &host_id, Some("/workspace/foo"), Some(&slug), true),
        None
    );
    assert_eq!(
        resolve_daily_audit_target(true, &host_id, Some("/workspace/foo"), Some(&slug), false),
        None
    );

    let expected_key = DailyAuditCacheKey {
        host_id: host_id.clone(),
        repo_key: "gh:acme/widget".to_string(),
    };
    assert_eq!(
        resolve_daily_audit_target(
            false,
            &host_id,
            Some("  /workspace/foo  "),
            Some(&slug),
            false,
        ),
        Some((
            host_id.clone(),
            slug.clone(),
            Some("/workspace/foo".to_string()),
            expected_key.clone(),
        ))
    );
    assert_eq!(
        resolve_daily_audit_target(false, &host_id, Some("   "), Some(&slug), false),
        Some((host_id, slug, None, expected_key))
    );
    Ok(())
}

#[test]
fn drag_autoscroll_tick_scrolls_every_interval_and_repaints_terminal_only() {
    let first = drag_autoscroll_tick(TerminalPaneRole::Center, 3, None);
    assert_eq!(
        first,
        DragAutoscrollTick::Scroll {
            lines: 3,
            dirty: PanelDirtyMask::TERMINAL
        }
    );
    assert_eq!(
        drag_autoscroll_tick(TerminalPaneRole::Center, -1, Some(Duration::from_millis(8))),
        DragAutoscrollTick::Wait
    );
    assert_eq!(
        drag_autoscroll_tick(TerminalPaneRole::Center, -1, Some(DRAG_AUTOSCROLL_INTERVAL)),
        DragAutoscrollTick::Scroll {
            lines: -1,
            dirty: PanelDirtyMask::TERMINAL
        }
    );
    assert_eq!(
        drag_autoscroll_tick(TerminalPaneRole::Center, 0, Some(Duration::from_secs(1))),
        DragAutoscrollTick::Stop
    );
    assert_eq!(
        drag_autoscroll_tick(TerminalPaneRole::Center, 0, None),
        DragAutoscrollTick::Stop
    );
}

#[test]
fn smooth_scroll_drops_the_offset_only_when_the_viewport_jumps_without_the_wheel() {
    assert!(
        !viewport_moved_without_wheel(None, (40, false)),
        "first frame after a wheel event"
    );
    assert!(!viewport_moved_without_wheel(
        Some((40, false)),
        (40, false)
    ));
    assert!(
        !viewport_moved_without_wheel(Some((40, true)), (42, true)),
        "followed output at the live bottom"
    );
    assert!(
        viewport_moved_without_wheel(Some((10, false)), (40, true)),
        "typing snapped to the bottom"
    );
    assert!(
        viewport_moved_without_wheel(Some((40, true)), (30, false)),
        "jumped up without the wheel"
    );
}

#[test]
fn scroll_dirty_mask_repaints_terminal_only_plus_chrome_for_dismissed_menu() {
    let siblings = [
        PanelDirtyMask::SIDEBAR,
        PanelDirtyMask::AMBIENT,
        PanelDirtyMask::RIGHT_DRAWER,
        PanelDirtyMask::STATUS_BAR,
    ];
    for dismissed in [false, true] {
        let mask = TerminalPaneRole::Center.scroll_dirty_mask(dismissed);
        assert!(mask.contains(PanelDirtyMask::TERMINAL));
        assert!(siblings.iter().all(|panel| !mask.contains(*panel)));
        assert_eq!(mask.contains(PanelDirtyMask::SHELL_CHROME), dismissed);
    }
}

#[test]
fn focus_activation_action_covers_external_app_terminal_and_activate_flag()
-> Result<(), Box<dyn std::error::Error>> {
    let size = TerminalSize::new(120, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        size,
        |sz| Ok(SimTerminalBackend::new(sz)),
    );

    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), false),
        FocusActivationAction::None
    );
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), true),
        FocusActivationAction::ActivateOwOMuxWindow
    );

    let term_id = runtime.spawn_local_session("shell".into(), None)?;
    let ext_target = owo_mux_core::ExternalAppTarget {
        bundle_id: Some("net.runelite.launcher".into()),
        app_name: Some("RuneLite".into()),
        pid: None,
        surface: None,
        subtitle: None,
        window_key: None,
    };
    let ext_id = runtime.register_external_app_session("OSRS".into(), ext_target, None)?;

    // Focused terminal Session: activate=true raises OwO Mux, activate=false does nothing.
    runtime.focus_session(term_id)?;
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), true),
        FocusActivationAction::ActivateOwOMuxWindow
    );
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), false),
        FocusActivationAction::None
    );

    // Cycling (`Cmd+Down` / `CycleSession`) onto the external_app Session activates the external app when activate=true and stays silent when activate=false.
    assert_eq!(runtime.focus_next_session(), Some(ext_id));
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), true),
        FocusActivationAction::ActivateExternalApp(ext_id)
    );
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), false),
        FocusActivationAction::None
    );

    // Jump Next Attention onto an external_app Session activates the external app when activate=true.
    runtime.focus_session(term_id)?;
    runtime.set_session_status_with_subtitle(ext_id, SessionStatus::NeedsAttention, None)?;
    assert_eq!(runtime.focus_next_attention_session(), Some(ext_id));
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), true),
        FocusActivationAction::ActivateExternalApp(ext_id)
    );
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), false),
        FocusActivationAction::None
    );

    // Closing an active terminal Session that falls back to an external_app Session activates it interactively, but not for headless closes or inactive-session closes.
    let extra_term = runtime.spawn_local_session("extra".into(), None)?;
    runtime.focus_session(ext_id)?;
    runtime.close_session(extra_term)?;
    assert_eq!(
        resolve_close_fallback_activation_action(runtime.controller(), false, true),
        None
    );

    runtime.focus_session(term_id)?;
    runtime.close_session(term_id)?;
    assert_eq!(runtime.controller().active_session_id(), Some(ext_id));
    assert_eq!(
        resolve_close_fallback_activation_action(runtime.controller(), true, true),
        Some(ext_id)
    );
    assert_eq!(
        resolve_close_fallback_activation_action(runtime.controller(), true, false),
        None
    );

    Ok(())
}

#[test]
fn headless_surface_external_app_focus_routing_and_activation_rules()
-> Result<(), Box<dyn std::error::Error>> {
    let size = TerminalSize::new(120, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        size,
        |sz| Ok(SimTerminalBackend::new(sz)),
    );

    let print_jobs = owo_mux_core::ExternalAppTarget::parse_surface("print/jobs")?;
    let surface_ext_id = runtime.register_external_app_session(
        "Bambu X1C".into(),
        owo_mux_core::ExternalAppTarget::from_surface(print_jobs.clone(), None)?,
        None,
    )?;
    runtime.focus_session(surface_ext_id)?;

    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), true),
        FocusActivationAction::ActivateOwOMuxWindow
    );
    assert_eq!(
        resolve_focus_activation_action(runtime.controller(), false),
        FocusActivationAction::None
    );

    assert_eq!(
        resolve_external_app_surface_focus_route(print_jobs.clone(), true),
        ExternalAppSurfaceFocusRoute::OpenWebView(print_jobs.clone())
    );
    assert_eq!(
        resolve_external_app_surface_focus_route(print_jobs, false),
        ExternalAppSurfaceFocusRoute::PretypeBrewInstall("brew install OwO-Workshop/tap/owo")
    );
    assert!(!OWO_CLI_BREW_INSTALL_COMMAND.ends_with('\n'));
    assert!(!OWO_CLI_BREW_INSTALL_COMMAND.ends_with('\r'));

    Ok(())
}

#[test]
fn resolve_helper_session_spawn_command_loads_owo_skill_or_falls_back_to_shell() {
    let agents = AgentRegistry::builtin();
    let local_host = Host::local(HostId::new("local"), "Local");
    let owo_bin = Path::new("/opt/homebrew/bin/owo");

    let (claude_id, claude_spawn) = resolve_helper_session_spawn_command(
        &agents,
        "claude",
        None,
        Some("low"),
        Some(owo_bin),
        false,
        &local_host,
        "/bin/zsh",
    );
    assert_eq!(claude_id.as_deref(), Some("claude"));
    assert!(claude_spawn.program.is_some());
    assert!(
        claude_spawn
            .args
            .iter()
            .any(|arg| arg.contains("/owo-harness:owo")),
        "claude helper spawn must pass /owo-harness:owo prompt: {:?}",
        claude_spawn.args
    );
    assert!(
        claude_spawn
            .args
            .iter()
            .any(|arg| arg.contains("--effort") && arg.contains("low")),
        "claude helper spawn must pass explicit helper_effort: {:?}",
        claude_spawn.args
    );
    assert!(
        claude_spawn
            .args
            .iter()
            .any(|arg| arg.contains("--mcp-config") && arg.contains("/opt/homebrew/bin/owo")),
        "claude helper spawn must pre-wire owo mcp via --mcp-config: {:?}",
        claude_spawn.args
    );
    let claude_cmd = claude_spawn.args.join(" ");
    let mcp_idx = claude_cmd.find("'--mcp-config'");
    let terminator_idx =
        mcp_idx.and_then(|idx| claude_cmd[idx..].find("'--'").map(|offset| idx + offset));
    let prompt_idx = claude_cmd.find("'/owo-harness:owo'");
    assert!(
        matches!(
            (mcp_idx, terminator_idx, prompt_idx),
            (Some(mcp), Some(term), Some(prompt)) if mcp < term && term < prompt
        ),
        "claude helper spawn must separate variadic --mcp-config from positional /owo-harness:owo with --: {claude_cmd}"
    );

    // Default claude helper defaults --effort to low when helper_effort is unset.
    let (_, claude_default_spawn) = resolve_helper_session_spawn_command(
        &agents,
        "claude",
        None,
        None,
        Some(owo_bin),
        false,
        &local_host,
        "/bin/zsh",
    );
    assert!(
        claude_default_spawn
            .args
            .join(" ")
            .contains("'--effort' 'low'"),
        "claude helper spawn must default to --effort low when unset: {:?}",
        claude_default_spawn.args
    );

    // Default agy helper passes fast Gemini 4 Neon low model, --effort low, and /owo-harness:owo.
    let (agy_id, agy_spawn) = resolve_helper_session_spawn_command(
        &agents,
        "agy",
        None,
        None,
        Some(owo_bin),
        false,
        &local_host,
        "/bin/zsh",
    );
    assert_eq!(agy_id.as_deref(), Some("agy"));
    assert!(
        agy_spawn
            .args
            .iter()
            .any(|arg| arg.contains("/owo-harness:owo")),
        "agy helper spawn must pass /owo-harness:owo prompt: {:?}",
        agy_spawn.args
    );
    assert!(
        agy_spawn
            .args
            .iter()
            .any(|arg| arg.contains("gemini-4-neon-low")),
        "agy helper spawn must default to fast Neon low model: {:?}",
        agy_spawn.args
    );
    assert!(
        agy_spawn
            .args
            .iter()
            .any(|arg| arg.contains("--effort") && arg.contains("low")),
        "agy helper spawn must default to --effort low: {:?}",
        agy_spawn.args
    );

    // Explicit helper_model and helper_effort override defaults.
    let (_, custom_spawn) = resolve_helper_session_spawn_command(
        &agents,
        "agy",
        Some("gemini-4-neon-high"),
        Some("high"),
        None,
        false,
        &local_host,
        "/bin/zsh",
    );
    assert!(
        custom_spawn
            .args
            .iter()
            .any(|arg| arg.contains("gemini-4-neon-high")),
        "explicit helper_model must override default: {:?}",
        custom_spawn.args
    );
    assert!(
        custom_spawn
            .args
            .iter()
            .any(|arg| arg.contains("--effort") && arg.contains("high")),
        "explicit helper_effort must override default: {:?}",
        custom_spawn.args
    );

    let (zsh_id, zsh_spawn) = resolve_helper_session_spawn_command(
        &agents,
        "zsh",
        None,
        None,
        Some(owo_bin),
        false,
        &local_host,
        "/bin/zsh",
    );
    assert_eq!(zsh_id.as_deref(), Some("zsh"));
    assert!(zsh_spawn.program.is_none());
    assert!(zsh_spawn.args.is_empty());
}

#[test]
fn helper_agent_and_model_take_precedence_over_shared_defaults() {
    let agents = AgentRegistry::builtin();
    let local_host = Host::local(HostId::new("local"), "Local");

    // Regression (#746): explicit [dispatch].helper_agent = "agy" + helper_model = "gemini-4-neon-low"
    // must win over shared_defaults.default_coding_agent = "claude" (default_model = None).
    let shared_claude = OwoSharedDefaultsConfig {
        default_coding_agent: Some("claude".to_string()),
        default_model: None,
        ..OwoSharedDefaultsConfig::default()
    };
    let mut tickets_agy = TicketsConfig::default();
    tickets_agy.helper_agent = Some("agy".to_string());
    tickets_agy.helper_model = Some("gemini-4-neon-low".to_string());
    let (agent, model) = resolve_helper_agent_and_model(&tickets_agy, &shared_claude, "claude");
    assert_eq!(agent, "agy");
    assert_eq!(model, Some("gemini-4-neon-low"));

    let (resolved_profile, spawn) = resolve_helper_session_spawn_command(
        &agents,
        &agent,
        model,
        None,
        None,
        false,
        &local_host,
        "/bin/zsh",
    );
    assert_eq!(resolved_profile.as_deref(), Some("agy"));
    let joined = spawn.args.join(" ");
    assert!(
        joined.contains("'agy'")
            && joined.contains("--model")
            && joined.contains("gemini-4-neon-low"),
        "expected agy with gemini-4-neon-low, got: {joined}"
    );
    assert!(
        !joined.contains("'claude'"),
        "helper spawn must not launch claude when helper_agent = agy: {joined}"
    );

    // Explicit helper_agent without helper_model must not inherit an incompatible shared default_model.
    let shared_claude_with_model = OwoSharedDefaultsConfig {
        default_coding_agent: Some("claude".to_string()),
        default_model: Some("claude-sonnet-4-6".to_string()),
        ..OwoSharedDefaultsConfig::default()
    };
    let mut tickets_agy_no_model = TicketsConfig::default();
    tickets_agy_no_model.helper_agent = Some("agy".to_string());
    tickets_agy_no_model.helper_model = None;
    let (agent_no_model, model_no_model) =
        resolve_helper_agent_and_model(&tickets_agy_no_model, &shared_claude_with_model, "claude");
    assert_eq!(agent_no_model, "agy");
    assert_eq!(model_no_model, None);

    // When [dispatch].helper_agent and helper_model are unset, fall back to shared defaults.
    let tickets_unset = TicketsConfig::default();
    let (fallback_agent, fallback_model) =
        resolve_helper_agent_and_model(&tickets_unset, &shared_claude_with_model, "codex");
    assert_eq!(fallback_agent, "claude");
    assert_eq!(fallback_model, Some("claude-sonnet-4-6"));
}

#[test]
fn restore_startup_sessions_forwards_helper_model_and_effort_to_helper_spawn()
-> Result<(), Box<dyn std::error::Error>> {
    let local_id = HostId::new("local");
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id.clone(), "Local"),
        AppSessionBackend::sim(BTreeMap::new()),
        size,
        AppTerminalBackend::new_live,
    );
    let mut buddies = BuddiesSliverState::new();
    let agents = AgentRegistry::builtin();
    let mut last_error = None;
    let saved_state = PersistedSessionsState {
        sessions: vec![PersistedSession {
            host_id: local_id,
            title: "OwO Helper".into(),
            user_named: true,
            working_directory: Some("/tmp".into()),
            linked_ticket_id: None,
            buddy_species: None,
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: false,
            tmux_pane_id: None,
            folder_id: None,
            agent_profile: Some("claude".into()),
            webview: None,
            built_in_webview: None,
            is_helper: true,
        }],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };

    let _restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        Some(saved_state),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &agents,
            dangerously_skip_permissions: false,
            helper_model: Some("claude-sonnet-4-6"),
            helper_effort: Some("medium"),
        },
        &mut last_error,
    );
    assert_eq!(last_error, None);
    let helper_id = runtime
        .controller()
        .helper_session_id()
        .ok_or("expected restored helper session")?;
    let spawned = runtime
        .session_backend()
        .as_sim()
        .and_then(|sim| sim.spawn_config(helper_id))
        .ok_or("expected spawn config for restored helper session")?;
    let joined = spawned.args.join(" ");
    assert!(
        joined.contains("--model") && joined.contains("claude-sonnet-4-6"),
        "restored helper must forward configured helper_model: {joined}"
    );
    assert!(
        joined.contains("--effort") && joined.contains("medium"),
        "restored helper must forward configured helper_effort: {joined}"
    );
    // Helper-only saved state must NOT count toward `restored_local_count` or remain
    // Center Stage active — startup must spawn and focus a regular default local shell.
    let active_id = runtime
        .controller()
        .active_session_id()
        .ok_or("expected regular fallback local session focused on startup")?;
    assert_ne!(active_id, helper_id);
    assert!(
        runtime
            .controller()
            .session(active_id)
            .is_some_and(|session| !session.is_helper)
    );
    Ok(())
}

#[test]
fn finalize_docked_helper_spawn_closes_stale_helpers_and_never_steals_center_stage()
-> Result<(), Box<dyn std::error::Error>> {
    let local_id = HostId::new("local");
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id, "Local"),
        AppSessionBackend::sim(BTreeMap::new()),
        size,
        AppTerminalBackend::new_live,
    );

    // 1. Spawning Helper when Center Stage has no active session (`previous_active == None`)
    // must clear `active_session_id` so Helper never becomes Center Stage active.
    let helper_one = runtime.spawn_local_session("OwO Helper".into(), None)?;
    finalize_docked_helper_spawn(&mut runtime, helper_one, None, None);
    assert_eq!(runtime.controller().helper_session_id(), Some(helper_one));
    assert_eq!(runtime.controller().active_session_id(), None);

    // 2. Relaunching Helper after the first Helper exits (or is idle) closes the stale Helper
    // instead of demoting `is_helper = false` into the sidebar.
    runtime
        .session_backend_mut()
        .as_sim_mut()
        .ok_or("expected sim backend")?
        .push_exit(helper_one, Some(0))?;
    let _ = runtime.pump_events_detailed_at(1_000)?;
    assert_eq!(runtime.controller().helper_session_id(), None);

    let helper_two = runtime.spawn_local_session("OwO Helper".into(), None)?;
    finalize_docked_helper_spawn(&mut runtime, helper_two, None, None);
    assert!(
        runtime.controller().session(helper_one).is_none(),
        "stale Helper session must be closed, never demoted into sidebar"
    );
    assert_eq!(runtime.controller().sessions().len(), 1);
    assert_eq!(runtime.controller().helper_session_id(), Some(helper_two));
    assert_eq!(runtime.controller().active_session_id(), None);

    // 3. Spawning Helper while a regular session is active restores that regular session.
    let regular = runtime.spawn_local_session("Main".into(), None)?;
    runtime.focus_session(regular)?;
    let helper_three = runtime.spawn_local_session("OwO Helper".into(), None)?;
    finalize_docked_helper_spawn(&mut runtime, helper_three, None, Some(regular));
    assert!(runtime.controller().session(helper_two).is_none());
    assert_eq!(runtime.controller().helper_session_id(), Some(helper_three));
    assert_eq!(runtime.controller().active_session_id(), Some(regular));
    Ok(())
}

/// Test helper exercising the unified pane wheel-dispatch pipeline on the docked Helper session.
fn dispatch_test_helper_scroll_wheel(
    runtime: &mut AppRuntime,
    event: &ScrollWheelEvent,
    scroll: &mut crate::panels::TerminalScrollController,
    selection: &TerminalSelectionState,
    snapshot: Option<&owo_mux_core::TerminalSnapshot>,
    scroll_multiplier: f32,
    line_height_px: f32,
) -> Result<bool, CoreError> {
    let Some(session_id) = runtime.controller().helper_session_id() else {
        return Ok(false);
    };
    let mouse_tracking = runtime.session_mouse_tracking_enabled(session_id)?;
    let mouse_tracking_wheel = mouse_tracking && !event.modifiers.shift;
    let (delta_lines, remainder) = wheel_scroll_lines(
        event,
        scroll.pixel_remainder,
        false,
        mouse_tracking_wheel,
        scroll_multiplier,
        line_height_px,
    );
    scroll.record_wheel(
        remainder,
        matches!(event.delta, ScrollDelta::Pixels(_)) && !mouse_tracking_wheel,
    );
    let Some(inverted_delta) = delta_lines.checked_neg() else {
        return Ok(false);
    };
    if inverted_delta == 0 {
        return Ok(false);
    }
    if mouse_tracking_wheel {
        if let Some((surface, surface_x_px, surface_y_px, cell)) =
            snapshot.and_then(|snap| selection.mouse_surface_and_position(event.position, snap))
        {
            let wheel_button = if delta_lines > 0 {
                TerminalMouseButton::ScrollUp
            } else {
                TerminalMouseButton::ScrollDown
            };
            let steps = delta_lines
                .unsigned_abs()
                .min(MAX_MOUSE_WHEEL_STEPS_PER_EVENT);
            let mouse_event = TerminalMouseEvent {
                action: TerminalMouseAction::Press,
                button: Some(wheel_button),
                modifiers: to_key_modifiers(event.modifiers),
                surface_x_px,
                surface_y_px,
                cell,
                any_button_pressed: false,
            };
            return runtime.send_mouse_wheel_to_session(session_id, &mouse_event, surface, steps);
        }
        return Ok(false);
    }
    if !mouse_tracking && runtime.send_alt_scroll_to_session(session_id, delta_lines)? {
        return Ok(true);
    }
    runtime.scroll_session_viewport(session_id, TerminalScroll::Delta(inverted_delta))?;
    Ok(true)
}

#[test]
fn helper_scroll_wheel_accumulates_fractional_trackpad_pixels_across_events()
-> Result<(), Box<dyn std::error::Error>> {
    let local_id = HostId::new("local");
    let size = TerminalSize::new(40, 4, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id, "Local"),
        AppSessionBackend::sim(BTreeMap::new()),
        size,
        AppTerminalBackend::new_live,
    );
    let helper_id = runtime.spawn_local_session("OwO Helper".into(), None)?;
    finalize_docked_helper_spawn(&mut runtime, helper_id, None, None);

    // Push enough lines to populate scrollback above the 4-row viewport.
    let output: String = (0..20).map(|i| format!("line-{i:02}\r\n")).collect();
    runtime
        .session_backend_mut()
        .as_sim_mut()
        .ok_or("expected sim backend")?
        .push_output(helper_id, output.into_bytes())?;
    let _ = runtime.pump_events_detailed_at(100)?;
    let initial_snapshot = runtime
        .snapshot_session_shared(helper_id)?
        .ok_or("expected helper snapshot")?;
    assert!(initial_snapshot.scrollback.viewport_top > initial_snapshot.scrollback.first_row);

    let helper_selection = TerminalSelectionState::new(8.0);
    let mut scroll = crate::panels::TerminalScrollController::default();
    let line_height_px = 16.0_f32;
    let scroll_multiplier = f32::from(owo_mux_core::DEFAULT_MOUSE_SCROLL_MULTIPLIER);

    // Three sub-line trackpad ticks (+6px each = +18px > 16px line height):
    // the first two accumulate without scrolling; the third crosses one line.
    let tick = |touch_phase| ScrollWheelEvent {
        position: gpui::point(px(20.0), px(20.0)),
        delta: ScrollDelta::Pixels(gpui::point(px(0.0), px(6.0))),
        modifiers: gpui::Modifiers::default(),
        touch_phase,
    };
    assert!(!dispatch_test_helper_scroll_wheel(
        &mut runtime,
        &tick(gpui::TouchPhase::Started),
        &mut scroll,
        &helper_selection,
        Some(&initial_snapshot),
        scroll_multiplier,
        line_height_px,
    )?);
    assert!((scroll.pixel_remainder - 6.0).abs() < 0.01);

    assert!(!dispatch_test_helper_scroll_wheel(
        &mut runtime,
        &tick(gpui::TouchPhase::Moved),
        &mut scroll,
        &helper_selection,
        Some(&initial_snapshot),
        scroll_multiplier,
        line_height_px,
    )?);
    assert!((scroll.pixel_remainder - 12.0).abs() < 0.01);

    assert!(dispatch_test_helper_scroll_wheel(
        &mut runtime,
        &tick(gpui::TouchPhase::Moved),
        &mut scroll,
        &helper_selection,
        Some(&initial_snapshot),
        scroll_multiplier,
        line_height_px,
    )?);
    assert!((scroll.pixel_remainder - 2.0).abs() < 0.01);

    let scrolled_snapshot = runtime
        .snapshot_session_shared(helper_id)?
        .ok_or("expected helper snapshot")?;
    assert!(
        scrolled_snapshot.scrollback.viewport_top < initial_snapshot.scrollback.viewport_top,
        "accumulated fractional trackpad pixels must scroll helper viewport"
    );
    Ok(())
}

#[test]
fn helper_scroll_wheel_forwards_mouse_tracking_and_shift_bypasses_to_scrollback()
-> Result<(), Box<dyn std::error::Error>> {
    let local_id = HostId::new("local");
    let size = TerminalSize::new(40, 6, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id, "Local"),
        AppSessionBackend::sim(BTreeMap::new()),
        size,
        AppTerminalBackend::new_live,
    );
    let regular_id = runtime.spawn_local_session("Main".into(), None)?;
    runtime.focus_session(regular_id)?;
    let helper_id = runtime.spawn_local_session("OwO Helper".into(), None)?;
    finalize_docked_helper_spawn(&mut runtime, helper_id, None, Some(regular_id));

    // Populate scrollback, then enable normal + SGR mouse tracking on Helper (as a TUI agent does).
    let mut output: String = (0..20).map(|i| format!("helper-line-{i:02}\r\n")).collect();
    output.push_str("\x1b[?1000;1006h");
    runtime
        .session_backend_mut()
        .as_sim_mut()
        .ok_or("expected sim backend")?
        .push_output(helper_id, output.into_bytes())?;
    let _ = runtime.pump_events_detailed_at(100)?;
    assert!(runtime.session_mouse_tracking_enabled(helper_id)?);

    let snapshot = runtime
        .snapshot_session_shared(helper_id)?
        .ok_or("expected helper snapshot")?;
    let mut helper_selection = TerminalSelectionState::new(8.0);
    helper_selection.update_geometry_with_padding(
        Bounds::new(
            gpui::point(px(100.0), px(50.0)),
            gpui::size(px(340.0), px(116.0)),
        ),
        8.0,
        16.0,
        10.0,
        10.0,
    );

    let mut scroll = crate::panels::TerminalScrollController::default();
    let line_height_px = 16.0_f32;
    let scroll_multiplier = f32::from(owo_mux_core::DEFAULT_MOUSE_SCROLL_MULTIPLIER);

    // 1. Plain wheel up forwards SGR wheel-up (button 64) to Helper PTY, not the active center session.
    let wheel_up = ScrollWheelEvent {
        position: gpui::point(px(126.0), px(76.0)),
        delta: ScrollDelta::Lines(gpui::point(0.0, 1.0)),
        modifiers: gpui::Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
    };
    assert!(dispatch_test_helper_scroll_wheel(
        &mut runtime,
        &wheel_up,
        &mut scroll,
        &helper_selection,
        Some(&snapshot),
        scroll_multiplier,
        line_height_px,
    )?);

    let sim = runtime
        .session_backend()
        .as_sim()
        .ok_or("expected sim backend")?;
    let helper_written = String::from_utf8_lossy(
        sim.written_input(helper_id)
            .ok_or("expected helper input")?,
    );
    assert!(
        helper_written.contains("\x1b[<64;"),
        "expected SGR wheel-up sequence in helper PTY, got: {helper_written:?}"
    );
    assert!(
        sim.written_input(regular_id)
            .ok_or("expected regular input")?
            .is_empty(),
        "helper wheel must never write to the center-stage active session"
    );
    assert_eq!(
        runtime
            .snapshot_session_shared(helper_id)?
            .ok_or("expected helper snapshot")?
            .scrollback
            .viewport_top,
        snapshot.scrollback.viewport_top,
        "mouse-tracked wheel must not scroll local viewport"
    );

    // 2. Shift+wheel bypasses mouse tracking and scrolls Helper's local scrollback instead.
    let written_len_before_shift = runtime
        .session_backend()
        .as_sim()
        .ok_or("expected sim backend")?
        .written_input(helper_id)
        .ok_or("expected helper input")?
        .len();
    let shift_wheel_up = ScrollWheelEvent {
        position: gpui::point(px(126.0), px(76.0)),
        delta: ScrollDelta::Lines(gpui::point(0.0, 1.0)),
        modifiers: gpui::Modifiers {
            shift: true,
            ..gpui::Modifiers::default()
        },
        touch_phase: gpui::TouchPhase::Moved,
    };
    assert!(dispatch_test_helper_scroll_wheel(
        &mut runtime,
        &shift_wheel_up,
        &mut scroll,
        &helper_selection,
        Some(&snapshot),
        scroll_multiplier,
        line_height_px,
    )?);
    assert_eq!(
        runtime
            .session_backend()
            .as_sim()
            .ok_or("expected sim backend")?
            .written_input(helper_id)
            .ok_or("expected helper input")?
            .len(),
        written_len_before_shift,
        "Shift+wheel must not forward mouse report bytes to helper PTY"
    );
    assert!(
        runtime
            .snapshot_session_shared(helper_id)?
            .ok_or("expected helper snapshot")?
            .scrollback
            .viewport_top
            < snapshot.scrollback.viewport_top,
        "Shift+wheel must scroll helper local viewport scrollback"
    );
    Ok(())
}

#[test]
fn helper_scroll_wheel_forwards_alt_scroll_arrows_on_alternate_screen()
-> Result<(), Box<dyn std::error::Error>> {
    let local_id = HostId::new("local");
    let size = TerminalSize::new(40, 6, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id, "Local"),
        AppSessionBackend::sim(BTreeMap::new()),
        size,
        AppTerminalBackend::new_live,
    );
    let helper_id = runtime.spawn_local_session("OwO Helper".into(), None)?;
    finalize_docked_helper_spawn(&mut runtime, helper_id, None, None);

    // Enter alternate screen with DECSET 1007 (ALT_SCROLL) enabled and no mouse tracking.
    runtime
        .session_backend_mut()
        .as_sim_mut()
        .ok_or("expected sim backend")?
        .push_output(helper_id, b"\x1b[?1049h\x1b[?1007h".to_vec())?;
    let _ = runtime.pump_events_detailed_at(100)?;
    assert!(!runtime.session_mouse_tracking_enabled(helper_id)?);

    let snapshot = runtime
        .snapshot_session_shared(helper_id)?
        .ok_or("expected helper snapshot")?;
    let helper_selection = TerminalSelectionState::new(8.0);
    let mut scroll = crate::panels::TerminalScrollController::default();
    let wheel_down = ScrollWheelEvent {
        position: gpui::point(px(20.0), px(20.0)),
        delta: ScrollDelta::Lines(gpui::point(0.0, -1.0)),
        modifiers: gpui::Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
    };
    assert!(dispatch_test_helper_scroll_wheel(
        &mut runtime,
        &wheel_down,
        &mut scroll,
        &helper_selection,
        Some(&snapshot),
        1.0,
        16.0,
    )?);

    let sim = runtime
        .session_backend()
        .as_sim()
        .ok_or("expected sim backend")?;
    let written = sim
        .written_input(helper_id)
        .ok_or("expected helper input")?;
    assert!(
        written == b"\x1b[B" || written == b"\x1bOB",
        "expected Down arrow sequence for alt-scroll wheel down, got: {written:?}"
    );
    Ok(())
}

#[test]
fn restore_startup_sessions_skips_helper_for_active_focus() -> Result<(), Box<dyn std::error::Error>>
{
    let local_id = HostId::new("local");
    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id.clone(), "Local"),
        AppSessionBackend::sim(BTreeMap::new()),
        size,
        AppTerminalBackend::new_live,
    );
    let mut buddies = BuddiesSliverState::new();
    let agents = AgentRegistry::builtin();
    let mut last_error = None;
    let saved_state = PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: local_id.clone(),
                title: "OwO Helper".into(),
                user_named: true,
                working_directory: Some("/tmp".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: None,
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: true,
            },
            PersistedSession {
                host_id: local_id,
                title: "Work".into(),
                user_named: true,
                working_directory: Some("/tmp".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: None,
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };

    let _restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        Some(saved_state),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );
    assert_eq!(last_error, None);
    let active_session = runtime
        .controller()
        .active_session_id()
        .and_then(|id| runtime.controller().session(id))
        .ok_or("expected regular session focused on startup")?;
    assert!(!active_session.is_helper);
    assert_eq!(active_session.title, "Work");
    Ok(())
}

#[test]
fn claude_lifecycle_hooks_without_context_preserve_telemetry_until_context_reset_seq_advances()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{ClaudeHookTelemetryState, save_claude_hook_telemetry_to_home};

    let mut runtime = build_sim_runtime()?;
    let local_host = runtime.local_host_id().clone();
    let session_id =
        runtime.spawn_session(&local_host, "claude".to_string(), None, Vec::new(), None)?;
    let sid_1 = "11111111-1111-4111-8111-111111111111";
    let sid_2 = "22222222-2222-4222-8222-222222222222";
    let home = std::env::temp_dir().join(format!(
        "owo-mux-ctx-window-wipe-test-{}-{}",
        std::process::id(),
        session_id.raw()
    ));
    let _ = std::fs::remove_dir_all(&home);

    let seeded_ctx = AgentContextSnapshot {
        context_used_percent: 42,
        context_tokens: 420_000,
        context_window: 1_000_000,
        formatted_tokens: "420k".to_string(),
        model_label: Some("Claude Opus 4.6".to_string()),
        effort_label: Some("high".to_string()),
        raw_model: Some("claude-opus-4-6".to_string()),
        agent_session_id: None,
    };

    let mut seen = HashMap::new();
    let mut status_bar_ctx = HashMap::new();
    runtime.set_session_fallback_context_percent(session_id, Some(42), 1_050)?;
    status_bar_ctx.insert(session_id, seeded_ctx.clone());

    // Lifecycle hooks with state.context == None must NOT wipe existing context telemetry.
    let mut hook_state = ClaudeHookTelemetryState::default();
    assert!(hook_state.apply_claude_lifecycle_hook_json(
        "SessionStart",
        &format!(r#"{{"session_id":"{sid_1}","source":"startup"}}"#),
        1_100,
    ));
    assert!(hook_state.apply_claude_lifecycle_hook_json("UserPromptSubmit", "{}", 1_150));
    assert_eq!(hook_state.context_reset_seq, 0);
    assert!(hook_state.context.is_none());
    save_claude_hook_telemetry_to_home(&home, session_id.raw(), &hook_state)?;

    assert!(poll_local_claude_hook_telemetry_from_home(
        &home,
        &mut runtime,
        &mut seen,
        &mut status_bar_ctx,
        1_200,
    ));
    let session = runtime
        .controller()
        .session(session_id)
        .ok_or("missing session")?;
    assert_eq!(session.telemetry.context_used_percent, Some(42));
    assert_eq!(status_bar_ctx.get(&session_id), Some(&seeded_ctx));

    // SessionStart(source="clear") increments context_reset_seq and clears stale context.
    assert!(hook_state.apply_claude_lifecycle_hook_json(
        "SessionStart",
        &format!(r#"{{"session_id":"{sid_1}","source":"clear"}}"#),
        1_300,
    ));
    assert_eq!(hook_state.context_reset_seq, 1);
    save_claude_hook_telemetry_to_home(&home, session_id.raw(), &hook_state)?;

    assert!(poll_local_claude_hook_telemetry_from_home(
        &home,
        &mut runtime,
        &mut seen,
        &mut status_bar_ctx,
        1_350,
    ));
    let session = runtime
        .controller()
        .session(session_id)
        .ok_or("missing session")?;
    assert_eq!(session.telemetry.context_used_percent, None);
    assert!(!status_bar_ctx.contains_key(&session_id));

    // Subsequent lifecycle hook with same context_reset_seq preserves newly gathered context.
    runtime.set_session_fallback_context_percent(session_id, Some(18), 1_400)?;
    let fresh_ctx = AgentContextSnapshot {
        context_used_percent: 18,
        ..seeded_ctx.clone()
    };
    status_bar_ctx.insert(session_id, fresh_ctx.clone());
    assert!(hook_state.apply_claude_lifecycle_hook_json("PreToolUse", "{}", 1_450));
    assert_eq!(hook_state.context_reset_seq, 1);
    save_claude_hook_telemetry_to_home(&home, session_id.raw(), &hook_state)?;

    let _ = poll_local_claude_hook_telemetry_from_home(
        &home,
        &mut runtime,
        &mut seen,
        &mut status_bar_ctx,
        1_500,
    );
    let session = runtime
        .controller()
        .session(session_id)
        .ok_or("missing session")?;
    assert_eq!(session.telemetry.context_used_percent, Some(18));
    assert_eq!(status_bar_ctx.get(&session_id), Some(&fresh_ctx));

    // claude_session_id change increments context_reset_seq and clears stale context again.
    assert!(hook_state.apply_claude_lifecycle_hook_json(
        "UserPromptSubmit",
        &format!(r#"{{"session_id":"{sid_2}"}}"#),
        1_550,
    ));
    assert_eq!(hook_state.context_reset_seq, 2);
    save_claude_hook_telemetry_to_home(&home, session_id.raw(), &hook_state)?;

    assert!(poll_local_claude_hook_telemetry_from_home(
        &home,
        &mut runtime,
        &mut seen,
        &mut status_bar_ctx,
        1_600,
    ));
    let session = runtime
        .controller()
        .session(session_id)
        .ok_or("missing session")?;
    assert_eq!(session.telemetry.context_used_percent, None);
    assert!(!status_bar_ctx.contains_key(&session_id));

    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn probe_fallback_remote_hosts_resolves_remote_repo_and_surfaces_all_error_failure()
-> Result<(), Box<dyn std::error::Error>> {
    let hosts = vec![("offline".to_string(), None), ("mini".to_string(), None)];
    let expected = RepoSlug::parse("OwO-Workshop/owo-spec")?;

    // Skips an unreachable host and returns the first matching remote repo slug.
    let resolved = probe_fallback_remote_hosts(
        "/Volumes/Data/Office/OwO/owo-spec",
        &hosts,
        |alias, _, dir| match alias {
            "offline" => Err(CoreError::backend("ssh offline", "connection refused")),
            "mini" if dir == "/Volumes/Data/Office/OwO/owo-spec" => Ok(Some(expected.clone())),
            _ => Ok(None),
        },
    )?;
    assert_eq!(resolved, Some(expected));

    // Returns Err when every host fails with a transport error so negative cache isn't poisoned.
    let all_err = probe_fallback_remote_hosts(
        "/Volumes/Data/Office/OwO/owo-spec",
        &hosts,
        |alias, _, _| Err(CoreError::backend(format!("ssh {alias}"), "timeout")),
    );
    assert!(all_err.is_err());

    // Returns Ok(None) when at least one host succeeded cleanly with no repo match.
    let clean_none = probe_fallback_remote_hosts(
        "/Volumes/Data/not-a-repo",
        &hosts,
        |alias, _, _| match alias {
            "offline" => Err(CoreError::backend("ssh offline", "timeout")),
            _ => Ok(None),
        },
    )?;
    assert_eq!(clean_none, None);
    Ok(())
}

#[test]
fn speak_launch_cooldown_throttles_rapid_clicks_and_allows_retry_after_window() {
    let mut last_launch_ms = None;
    assert!(claim_speak_launch_cooldown(&mut last_launch_ms, 1_000));
    assert_eq!(last_launch_ms, Some(1_000));

    assert!(!claim_speak_launch_cooldown(&mut last_launch_ms, 1_000));
    assert!(!claim_speak_launch_cooldown(
        &mut last_launch_ms,
        1_000 + OWO_SPEAK_LAUNCH_COOLDOWN_MS - 1
    ));
    assert_eq!(last_launch_ms, Some(1_000));

    assert!(claim_speak_launch_cooldown(
        &mut last_launch_ms,
        1_000 + OWO_SPEAK_LAUNCH_COOLDOWN_MS
    ));
    assert_eq!(last_launch_ms, Some(1_000 + OWO_SPEAK_LAUNCH_COOLDOWN_MS));
}

#[test]
fn build_launch_owo_speak_command_uses_zero_shell_background_open() {
    let cmd = build_launch_owo_speak_command();
    assert_eq!(cmd.get_program(), std::ffi::OsStr::new("/usr/bin/open"));
    let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
    assert_eq!(
        args,
        vec![
            std::ffi::OsStr::new("-g"),
            std::ffi::OsStr::new("-a"),
            std::ffi::OsStr::new("OwO Speak"),
        ]
    );
}

#[test]
fn speak_event_batch_and_live_dictation_deadline_drive_pill_waveform_and_commit_refresh() {
    let mut panel = TranscriptsPanelState::default();
    let start = SpeakEventUpdate {
        kind: SpeakEventKind::StateChanged,
        dictating: Some(true),
        meeting_active: None,
        record_id: None,
        needs_refresh: true,
    };
    assert_eq!(apply_speak_event_batch(&mut panel, &[start], 1_000), (true, false));
    assert!(panel.is_live_dictating());
    assert_eq!(panel.listening_elapsed_ms(1_350), 350);
    assert_eq!(
        speak_live_dictation_deadline_ms(panel.is_live_dictating(), true, 1_350),
        Some(1_350 + SPEAK_DICTATION_ANIM_FRAME_MS)
    );
    assert_eq!(
        speak_live_dictation_deadline_ms(panel.is_live_dictating(), false, 1_350),
        None
    );

    let committed = SpeakEventUpdate {
        kind: SpeakEventKind::DictationCommitted,
        dictating: None,
        meeting_active: None,
        record_id: Some("rec-99".into()),
        needs_refresh: true,
    };
    assert_eq!(
        apply_speak_event_batch(&mut panel, &[committed], 2_000),
        (true, true)
    );
    assert!(!panel.is_live_dictating());
    assert_eq!(
        speak_live_dictation_deadline_ms(panel.is_live_dictating(), true, 2_000),
        None
    );

    let lagged = SpeakEventUpdate {
        kind: SpeakEventKind::Lagged,
        dictating: None,
        meeting_active: None,
        record_id: None,
        needs_refresh: true,
    };
    assert_eq!(apply_speak_event_batch(&mut panel, &[lagged], 2_500), (false, true));
}

#[test]
fn terminal_error_banner_spec_formats_host_message_fallback_and_configure_flag()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    controller.register_host(Host::remote_ssh(HostId::new("mini"), "Mac mini", "mini"))?;
    let local_id = controller.create_session(&HostId::new("local"), "Local".into(), None)?;
    let local_running = controller
        .session(local_id)
        .ok_or(CoreError::UnknownSession(local_id))?;
    assert_eq!(build_terminal_error_banner_spec(local_running), None);

    controller.set_session_status(local_id, SessionStatus::Error)?;
    let local_fallback = controller
        .session(local_id)
        .ok_or(CoreError::UnknownSession(local_id))?;
    let fallback_spec = build_terminal_error_banner_spec(local_fallback)
        .ok_or_else(|| CoreError::backend("test", "expected error banner spec"))?;
    assert_eq!(fallback_spec.host_id, HostId::new("local"));
    assert_eq!(fallback_spec.message, "Session exited with an error");
    assert!(!fallback_spec.offer_configure_host);

    let remote_id = controller.create_session(&HostId::new("mini"), "Mini".into(), None)?;
    controller.set_session_status(remote_id, SessionStatus::Error)?;
    controller.set_session_error_message(
        remote_id,
        Some("ssh connect failed: Could not resolve hostname mini".into()),
    )?;
    let remote_err = controller
        .session(remote_id)
        .ok_or(CoreError::UnknownSession(remote_id))?;
    let remote_spec = build_terminal_error_banner_spec(remote_err)
        .ok_or_else(|| CoreError::backend("test", "expected remote error banner spec"))?;
    assert_eq!(remote_spec.host_id, HostId::new("mini"));
    assert_eq!(
        remote_spec.message,
        "ssh connect failed: Could not resolve hostname mini"
    );
    assert!(remote_spec.offer_configure_host);
    Ok(())
}

#[test]
fn sync_drop_bridge_acceptance_updates_terminal_and_helper_flags_without_shell_chrome_render()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let bridge = macos_window::TerminalDropBridge::new(WakeupSignal::default());
    bridge.set_terminal_bounds(macos_window::StageLocalBounds {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 600.0,
    });
    bridge.set_helper_bounds(macos_window::StageLocalBounds {
        x: 800.0,
        y: 0.0,
        width: 400.0,
        height: 600.0,
    });
    assert_eq!(bridge.acceptance_flags(), (false, false));

    // Opening Helper with no center terminal session enables helper drops immediately.
    let helper_id = controller.create_session(&HostId::new("local"), "OwO Helper".into(), None)?;
    controller.set_session_helper(helper_id, true)?;
    sync_drop_bridge_acceptance(&bridge, &controller, false, true, false);
    assert_eq!(bridge.acceptance_flags(), (false, true));
    assert_eq!(
        bridge.hit_test_target(900.0, 200.0),
        Some(macos_window::TerminalDropTarget::HelperTerminal)
    );
    assert_eq!(bridge.hit_test_target(200.0, 200.0), None);

    // Focusing a center terminal session enables center terminal drops immediately.
    let term_id = controller.create_session(&HostId::new("local"), "Shell".into(), None)?;
    controller.focus_session(term_id)?;
    sync_drop_bridge_acceptance(&bridge, &controller, true, true, false);
    assert_eq!(bridge.acceptance_flags(), (true, true));
    assert_eq!(
        bridge.hit_test_target(200.0, 200.0),
        Some(macos_window::TerminalDropTarget::CenterTerminal)
    );

    // An open modal overlay disables both drop targets.
    sync_drop_bridge_acceptance(&bridge, &controller, true, true, true);
    assert_eq!(bridge.acceptance_flags(), (false, false));

    // Hiding the docked helper clears only helper drop acceptance.
    sync_drop_bridge_acceptance(&bridge, &controller, true, false, false);
    assert_eq!(bridge.acceptance_flags(), (true, false));

    // Switching center stage to a non-terminal view clears only center drop acceptance.
    sync_drop_bridge_acceptance(&bridge, &controller, false, true, false);
    assert_eq!(bridge.acceptance_flags(), (false, true));
    Ok(())
}

#[test]
fn center_panel_drop_bounds_include_sub_bar_and_sync_across_webview_switches()
-> Result<(), CoreError> {
    let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
    let term_id = controller.create_session(&HostId::new("local"), "Shell".into(), None)?;
    controller.focus_session(term_id)?;

    let bridge = macos_window::TerminalDropBridge::new(WakeupSignal::default());
    let panel_top = crate::theme::INSET_CANVAS_PADDING_PX
        + crate::theme::AMBIENT_SLIVER_HEIGHT_PX
        + crate::theme::INSET_CANVAS_GAP_PX
        + 1.0;
    let center_panel_bounds = macos_window::StageLocalBounds {
        x: 285.0,
        y: panel_top,
        width: 906.0,
        height: 684.0,
    };
    bridge.set_terminal_bounds(center_panel_bounds);
    sync_drop_bridge_acceptance(&bridge, &controller, true, false, false);

    // Dropping anywhere inside the 40px center-session-sub-bar hits CenterTerminal.
    let sub_bar_mid_y = panel_top + crate::theme::ROW2_SUB_BAR_HEIGHT_PX * 0.5;
    assert_eq!(
        bridge.hit_test_target(600.0, sub_bar_mid_y),
        Some(macos_window::TerminalDropTarget::CenterTerminal)
    );

    // Switching center stage to a webview clears center drop acceptance immediately.
    sync_drop_bridge_acceptance(&bridge, &controller, false, false, false);
    assert_eq!(bridge.hit_test_target(600.0, sub_bar_mid_y), None);
    assert_eq!(
        bridge.diagnostic_state(),
        (
            center_panel_bounds,
            macos_window::StageLocalBounds::default(),
            (false, false)
        )
    );

    // Switching back to terminal restores center drop acceptance immediately.
    sync_drop_bridge_acceptance(&bridge, &controller, true, false, false);
    assert_eq!(
        bridge.hit_test_target(600.0, sub_bar_mid_y),
        Some(macos_window::TerminalDropTarget::CenterTerminal)
    );
    Ok(())
}

#[test]
fn decide_clipboard_paste_prioritizes_file_urls_browser_images_and_shift_plain_text() {
    let photo = PathBuf::from("/Users/tester/Pictures/screenshot.png");
    assert_eq!(
        decide_clipboard_paste(
            vec![photo.clone()],
            Some("screenshot.png".to_string()),
            false,
            false,
        ),
        ClipboardPasteDecision::FileUrls(vec![photo.clone()])
    );
    // Browser "Copy Image": prefer image over accompanying URL/alt text on Cmd+V.
    assert_eq!(
        decide_clipboard_paste(
            Vec::new(),
            Some("https://example.com/pic.png".to_string()),
            true,
            false,
        ),
        ClipboardPasteDecision::ImageFallback {
            fallback_text: Some("https://example.com/pic.png".to_string()),
        }
    );
    // Cmd+Shift+V forces plain text even when file URLs or images are on the pasteboard.
    assert_eq!(
        decide_clipboard_paste(
            vec![photo],
            Some("https://example.com/pic.png".to_string()),
            true,
            true,
        ),
        ClipboardPasteDecision::PlainText("https://example.com/pic.png".to_string())
    );
    assert_eq!(
        decide_clipboard_paste(Vec::new(), Some("echo hi".to_string()), false, false),
        ClipboardPasteDecision::PlainText("echo hi".to_string())
    );
    assert_eq!(
        decide_clipboard_paste(Vec::new(), None, false, false),
        ClipboardPasteDecision::ImageFallback {
            fallback_text: None,
        }
    );

    // UTI priority checks for browser copied images vs rich text.
    assert!(should_prefer_pasteboard_image_over_text(&[
        "public.png".into(),
        "public.utf8-plain-text".into(),
    ]));
    assert!(should_prefer_pasteboard_image_over_text(&[
        "public.utf8-plain-text".into(),
        "public.html".into(),
        "public.tiff".into(),
    ]));
    assert!(!should_prefer_pasteboard_image_over_text(&[
        "public.utf8-plain-text".into(),
        "public.rtf".into(),
        "public.tiff".into(),
    ]));
    assert!(!should_prefer_pasteboard_image_over_text(&[
        "public.utf8-plain-text".into(),
    ]));
}

#[test]
fn ime_delegated_keystroke_gate_passes_printable_and_dead_keys_only() {
    let plain = key_modifiers(false, false, false, false);
    let shift = key_modifiers(false, false, false, true);
    let ctrl = key_modifiers(false, true, false, false);
    let opt = key_modifiers(false, false, true, false);
    let cmd = key_modifiers(true, false, false, false);

    assert!(is_ime_delegated_keystroke("a", plain, true, 0));
    assert!(is_ime_delegated_keystroke("A", shift, true, 0));
    assert!(is_ime_delegated_keystroke("e", opt, false, 0));
    assert!(!is_ime_delegated_keystroke("e", opt, true, 0));
    assert!(!is_ime_delegated_keystroke("c", ctrl, true, 0));
    assert!(!is_ime_delegated_keystroke("v", cmd, true, 0));
    assert!(!is_ime_delegated_keystroke("enter", plain, true, 0));
    assert!(!is_ime_delegated_keystroke("backspace", plain, true, 0));
    assert!(!is_ime_delegated_keystroke("up", plain, true, 0));
    assert!(!is_ime_delegated_keystroke(
        "a",
        plain,
        true,
        owo_mux_core::KITTY_FLAG_REPORT_ALL_KEYS
    ));

    assert_eq!(
        classify_input_key_kind("a", plain),
        owo_mux_core::InputKeyKind::Printable
    );
    assert_eq!(
        classify_input_key_kind("backspace", plain),
        owo_mux_core::InputKeyKind::Control
    );
    assert_eq!(
        classify_input_key_kind("up", plain),
        owo_mux_core::InputKeyKind::Navigation
    );
    assert_eq!(
        classify_input_key_kind("f5", plain),
        owo_mux_core::InputKeyKind::Function
    );
    assert_eq!(
        classify_input_key_kind("v", cmd),
        owo_mux_core::InputKeyKind::Shortcut
    );
    assert_eq!(
        classify_input_key_kind("c", ctrl),
        owo_mux_core::InputKeyKind::Control
    );
}

#[test]
fn terminal_key_ime_route_restores_focus_when_pane_blurred_and_delegates_only_when_focused() {
    let plain = key_modifiers(false, false, false, false);
    let ctrl = key_modifiers(false, true, false, false);

    assert_eq!(
        resolve_terminal_key_ime_route("a", plain, true, 0, true, false),
        TerminalKeyImeRoute::DelegateToIme
    );
    assert_eq!(
        resolve_terminal_key_ime_route("a", plain, true, 0, false, false),
        TerminalKeyImeRoute::RestorePaneFocusAndSendDirectly
    );
    assert_eq!(
        resolve_terminal_key_ime_route("a", plain, true, 0, true, true),
        TerminalKeyImeRoute::SendDirectly
    );
    assert_eq!(
        resolve_terminal_key_ime_route("backspace", plain, true, 0, false, false),
        TerminalKeyImeRoute::SendDirectly
    );
    assert_eq!(
        resolve_terminal_key_ime_route("c", ctrl, true, 0, true, false),
        TerminalKeyImeRoute::SendDirectly
    );
}

#[test]
fn clear_all_sessions_closes_user_sessions_preserves_helper_and_tracker_prunes_folders_and_clears_pending()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let remote_id = HostId::new("mini");
    runtime.register_host(Host::remote_ssh(remote_id.clone(), "Mac mini", "mini"))?;

    let folder_a = runtime.create_folder("Work")?;
    let folder_b = runtime.create_folder("Remote")?;

    let local_user_id = runtime.spawn_local_session("Local Shell".into(), None)?;
    runtime.set_session_folder(local_user_id, Some(&folder_a.id))?;

    let remote_user_id =
        runtime.spawn_session(&remote_id, "Remote Agent".into(), None, Vec::new(), None)?;
    runtime.set_session_folder(remote_user_id, Some(&folder_b.id))?;

    let (kanban_id, _) = runtime.open_built_in_webview_session(MuxBuiltInSurface::Kanban)?;

    let helper_id = runtime.spawn_local_session("OwO Helper".into(), None)?;
    runtime.set_session_helper(helper_id, true)?;

    let (tracker_id, _) =
        runtime.open_built_in_webview_session(MuxBuiltInSurface::SessionTracker)?;

    let mut pending_remote_sessions = vec![(
        1,
        PersistedSession {
            host_id: remote_id,
            title: "Pending Remote".into(),
            user_named: true,
            working_directory: Some("/srv/app".into()),
            linked_ticket_id: None,
            buddy_species: None,
            buddy_icon: None,
            custom_buddy_id: None,
            buddy_note: None,
            active: false,
            tmux_pane_id: Some("%9".into()),
            folder_id: Some(folder_b.id.clone()),
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        },
    )];

    let target_ids = clearable_user_session_ids(runtime.controller());
    assert_eq!(target_ids, vec![local_user_id, remote_user_id, kanban_id]);

    for &id in &target_ids {
        runtime.session_backend_mut().mark_force_kill_on_close(id);
    }
    let close_err = close_session_batch(target_ids, |id| runtime.close_session(id));
    assert_eq!(close_err, None);
    pending_remote_sessions.clear();
    assert_eq!(
        runtime.session_backend().killed_tmux_sessions(),
        &[local_user_id, remote_user_id]
    );

    let remaining_ids: Vec<SessionId> = runtime
        .controller()
        .sessions()
        .iter()
        .map(|session| session.id)
        .collect();
    assert_eq!(remaining_ids, vec![helper_id, tracker_id]);
    assert!(runtime.controller().folders().is_empty());
    assert!(pending_remote_sessions.is_empty());
    assert_eq!(runtime.controller().active_session_id(), Some(tracker_id));

    // Verify close_session_batch continues closing remaining IDs after an error and returns the first error.
    let mut visited = Vec::new();
    let first_err = close_session_batch(vec![local_user_id, remote_user_id, kanban_id], |id| {
        visited.push(id);
        if id == local_user_id {
            Err(CoreError::backend("test", "first error"))
        } else if id == kanban_id {
            Err(CoreError::backend("test", "second error"))
        } else {
            Ok(())
        }
    });
    assert_eq!(visited, vec![local_user_id, remote_user_id, kanban_id]);
    assert!(
        first_err
            .as_deref()
            .is_some_and(|msg| msg.contains("first error")),
        "expected first error, got {first_err:?}"
    );
    Ok(())
}

#[test]
fn reconcile_adopted_tmux_windows_preserves_persisted_titles_and_ignores_pane_title_overwrites()
-> Result<(), CoreError> {
    let (transport, wire_tx, cmd_rx) = OneShotTestTransport::pair();
    let local_id = HostId::new("local");
    let mini_id = HostId::new("mini");
    let remote_cfg = owo_mux_core::RemoteHostConfig::new(mini_id.clone(), "Mac mini", "mini")
        .map_err(CoreError::from)?;
    let remote_tmux = RemoteTmuxSessionBackend::with_transport(
        remote_cfg.clone(),
        transport,
        Duration::from_secs(30),
        Duration::from_secs(30),
    )?;
    let mut multi = MultiHostSessionBackend::new(
        local_id.clone(),
        crate::local_pty::LocalPtySessionBackend::new(),
    );
    multi.add_remote_host(mini_id.clone(), remote_tmux);

    let size = TerminalSize::new(80, 24, 8, 16)?;
    let mut runtime = CockpitRuntime::new(
        Host::local(local_id, "Local"),
        AppSessionBackend::live(multi),
        size,
        AppTerminalBackend::new_live,
    );
    runtime.register_host(remote_cfg.to_host())?;
    let mut buddies = BuddiesSliverState::new();
    let mut last_error = None;

    // Seed sessions.json with persisted entries (%1, %2) and leave %3 and %4 unpersisted.
    let temp_path = std::env::temp_dir().join(format!(
        "owo-mux-test-adopt-pin-recover-{}.json",
        std::process::id()
    ));
    let _temp_guard = TempFileGuard(temp_path.clone());
    let saved_state = PersistedSessionsState {
        sessions: vec![
            PersistedSession {
                host_id: mini_id.clone(),
                title: "Saved API Tab".into(),
                user_named: true,
                working_directory: Some("/Users/tester/owo-mux".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%1".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
            PersistedSession {
                host_id: mini_id.clone(),
                title: "Saved WSD".into(),
                user_named: false,
                working_directory: Some("/Users/tester/wsd".into()),
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: false,
                tmux_pane_id: Some("%2".into()),
                folder_id: None,
                agent_profile: None,
                webview: None,
                built_in_webview: None,
                is_helper: false,
            },
        ],
        folders: Vec::new(),
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    };
    save_sessions_state_atomic(&temp_path, &saved_state)
        .map_err(|err| CoreError::backend("save adopt test sessions", err.to_string()))?;

    let builtin_agents = AgentRegistry::builtin();
    let mut restored = restore_startup_sessions(
        &mut runtime,
        &mut buddies,
        load_startup_sessions_state(Some(&temp_path)),
        StartupRestoreOptions {
            home_dir: Some("/tmp"),
            default_sidebar_mode: SidebarMode::Expanded,
            agents: &builtin_agents,
            dangerously_skip_permissions: false,
            helper_model: None,
            helper_effort: None,
        },
        &mut last_error,
    );
    assert_eq!(last_error, None);
    // Clear saved_remote_roster_hosts so %3 and %4 are auto-adopted as newly discovered panes
    // on a first-time sync, while %1 and %2 match persisted clobbered entries.
    restored.saved_remote_roster_hosts.clear();

    send_test_wire(&wire_tx, "%begin 100 1 0\n%end 100 1 0\n")?;
    let _ = cmd_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|err| CoreError::backend("recv pause", err.to_string()))?;
    send_test_wire(&wire_tx, "%begin 100 2 1\n%end 100 2 1\n")?;
    let _ = cmd_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|err| CoreError::backend("recv list", err.to_string()))?;

    // %1/%2: persisted titles are preserved verbatim regardless of pane_title.
    // %3: unpersisted + custom window_name "worker" -> pins user_named=true.
    // %4: unpersisted + generic window_name "zsh" + CWD "/Users/tester/blog" -> "blog", user_named=false.
    send_test_wire(
        &wire_tx,
        concat!(
            "%begin 100 3 1\n",
            "$0\towo-mux\t@1\tapi\t%1\t/Users/tester/owo-mux\t0\t\t\t1001\tclaude\t⠋ Claude Code\n",
            "$0\towo-mux\t@2\tzsh\t%2\t/Users/tester/wsd\t0\t\t\t1002\tzsh\tworkstation.attlocal.net\n",
            "$0\towo-mux\t@3\tworker\t%3\t/Users/tester\t0\t\t\t1003\tclaude\tClaude Code\n",
            "$0\towo-mux\t@4\tzsh\t%4\t/Users/tester/blog\t0\t\t\t1004\tclaude\tClaude Code\n",
            "%end 100 3 1\n",
        ),
    )?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while !runtime
        .session_backend()
        .synced_tmux_host_ids()
        .contains(&mini_id)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut pruned_hosts = HashSet::new();
    let mut unadopted = Vec::new();
    let outcome = reconcile_discovered_panes_into_runtime(
        &mut runtime,
        &mut buddies.controller,
        &mut restored.pending_remote_sessions,
        &mut restored.live_saved_session_slots,
        false,
        false,
        &mut pruned_hosts,
        &mut restored.saved_remote_roster_hosts,
        &mut restored.dismissed_remote_panes,
        &mut unadopted,
        &mut restored.startup_fallback_shell_pending,
        &mut restored.next_session_label_number,
    );
    assert!(outcome.first_error.is_none());
    assert!(outcome.adopted_any);

    let by_pane = |pane_id: &str| {
        runtime
            .controller()
            .sessions()
            .iter()
            .find(|s| {
                runtime
                    .session_backend()
                    .session_tmux_pane_id(s.id)
                    .as_deref()
                    == Some(pane_id)
            })
            .map(|s| (s.id, s.title.clone(), s.user_named))
    };

    let (s1, t1, p1) = by_pane("%1").ok_or_else(|| CoreError::backend("test", "missing %1"))?;
    let (s2, t2, p2) = by_pane("%2").ok_or_else(|| CoreError::backend("test", "missing %2"))?;
    let (s3, t3, p3) = by_pane("%3").ok_or_else(|| CoreError::backend("test", "missing %3"))?;
    let (s4, t4, p4) = by_pane("%4").ok_or_else(|| CoreError::backend("test", "missing %4"))?;

    assert_eq!((t1.as_str(), p1), ("Saved API Tab", true));
    assert_eq!((t2.as_str(), p2), ("Saved WSD", false));
    assert_eq!((t3.as_str(), p3), ("owo-mux:worker", true));
    assert_eq!((t4.as_str(), p4), ("blog", false));

    // Pump events once: pane_title updates must never overwrite any session title.
    let poll = runtime.pump_events_detailed_at(2_000)?;
    assert_eq!(
        runtime.controller().session(s1).map(|s| s.title.as_str()),
        Some("Saved API Tab")
    );
    assert_eq!(
        runtime.controller().session(s2).map(|s| s.title.as_str()),
        Some("Saved WSD")
    );
    assert_eq!(
        runtime.controller().session(s3).map(|s| s.title.as_str()),
        Some("owo-mux:worker")
    );
    assert_eq!(
        runtime.controller().session(s4).map(|s| s.title.as_str()),
        Some("blog")
    );
    let _ = poll;

    // Close %3 to move it into unadopted_remote_panes, then re-attach and verify custom
    // window_name pinning and pane_title baseline seeding also hold on attach_unadopted_remote_pane_in_runtime.
    let closed_info = runtime.session_backend().session_pane_info(s3);
    runtime.close_session(s3)?;
    record_closed_remote_pane(
        runtime.local_host_id(),
        closed_info,
        &mut restored.dismissed_remote_panes,
        &mut restored.saved_remote_roster_hosts,
        &mut unadopted,
    );
    let reattached_s3 = attach_unadopted_remote_pane_in_runtime(
        &mut runtime,
        &mut unadopted,
        &mut restored.dismissed_remote_panes,
        &mini_id,
        "%3",
    )?;
    let reattached = runtime
        .controller()
        .session(reattached_s3)
        .ok_or_else(|| CoreError::backend("test", "missing reattached %3"))?;
    assert_eq!(reattached.title, "owo-mux:worker");
    assert!(reattached.user_named);
    Ok(())
}

#[test]
fn dropped_paste_surfaces_unknown_session_and_re_toasts_on_retry() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime()?;
    let missing = SessionId::new(99_999);
    let (mut last_error, mut last_toasted) = (None, None);
    let (mut toasts, mut bell) = (ToastCenter::new(), owo_mux_core::SimBellPlayer::new());
    let settings = owo_mux_core::NotificationSettings::default();
    assert!(!deliver_dropped_paste_in_runtime(
        &mut runtime,
        missing,
        "'/tmp/a.png'",
        false,
        &mut last_error,
        &mut last_toasted
    ));
    assert!(last_error.as_deref().is_some_and(|m| m.contains("99999")));
    assert!(sync_last_error_toast_into(
        &last_error,
        &mut last_toasted,
        &mut toasts,
        &settings,
        1_000,
        &mut bell
    ));
    assert!(!deliver_dropped_paste_in_runtime(
        &mut runtime,
        missing,
        "'/tmp/a.png'",
        false,
        &mut last_error,
        &mut last_toasted
    ));
    assert!(last_toasted.is_none());
    assert!(sync_last_error_toast_into(
        &last_error,
        &mut last_toasted,
        &mut toasts,
        &settings,
        2_000,
        &mut bell
    ));
    Ok(())
}

#[test]
fn cold_launch_url_buffer_queues_valid_links_drains_fifo_and_forwards_warm_links()
-> Result<(), CoreError> {
    let mut buffer = ColdLaunchUrlBuffer::new();
    assert_eq!(buffer.buffered_len(), 0);
    assert_eq!(
        buffer.push_raw_urls([
            "https://evil.example/room/join?host=a.b&id=1&k=secret",
            "owo://room/join?host=127.0.0.1&id=1&k=secret",
        ]),
        0
    );
    assert_eq!(buffer.buffered_len(), 0);

    assert_eq!(
        buffer.push_raw_urls([
            "owo://room/join?host=relay1.owo.dev&id=room-1&k=tok1",
            "owo://room/join?host=relay2.owo.dev&id=room-2&k=tok2",
        ]),
        2
    );
    assert_eq!(buffer.buffered_len(), 2);

    let delivered = Rc::new(RefCell::new(Vec::<String>::new()));
    let delivered_sink = Rc::clone(&delivered);
    let drained = buffer.attach_sink(move |link| {
        delivered_sink
            .borrow_mut()
            .push(format!("{}::{}", link.host, link.room_id));
    });
    assert_eq!(drained, 2);
    assert_eq!(buffer.buffered_len(), 0);
    assert_eq!(
        delivered.borrow().as_slice(),
        &[
            "relay1.owo.dev::room-1".to_string(),
            "relay2.owo.dev::room-2".to_string()
        ]
    );

    assert_eq!(
        buffer.push_raw_urls(["owo://room/join?host=relay3.owo.dev&id=room-3&k=tok3"]),
        1
    );
    assert_eq!(
        delivered.borrow().as_slice(),
        &[
            "relay1.owo.dev::room-1".to_string(),
            "relay2.owo.dev::room-2".to_string(),
            "relay3.owo.dev::room-3".to_string()
        ]
    );
    Ok(())
}

#[test]
fn pending_room_join_modal_blocks_input_supports_offline_fallback_and_zeroizes_on_cancel()
-> Result<(), CoreError> {
    assert!(!modal_overlay_blocks_input(false, false));
    assert!(modal_overlay_blocks_input(true, false));
    assert!(modal_overlay_blocks_input(false, true));
    assert!(modal_overlay_blocks_input(true, true));

    assert!(is_room_join_cancel_key("escape", KeyModifiers::default()));
    assert!(!is_room_join_cancel_key(
        "escape",
        KeyModifiers {
            platform: true,
            ..KeyModifiers::default()
        }
    ));
    assert!(!is_room_join_cancel_key("enter", KeyModifiers::default()));

    let link = owo_mux_core::parse_owo_room_join_url(
        "owo://room/join?host=relay.owo.dev&id=room-42&k=TOP_SECRET_ROOM_TOKEN",
    )?;
    let mut state = PendingRoomJoinState::new(link);
    assert!(state.error_message.is_none());
    assert!(state.browser_fallback_url.is_none());
    assert!(!format!("{state:?}").contains("TOP_SECRET_ROOM_TOKEN"));

    state.set_offline_fallback("owo-roomd offline".to_string());
    assert_eq!(state.error_message.as_deref(), Some("owo-roomd offline"));
    assert_eq!(
        state.browser_fallback_url.as_deref(),
        Some("https://relay.owo.dev/room/room-42")
    );
    assert!(
        !state
            .browser_fallback_url
            .as_deref()
            .unwrap_or("")
            .contains("TOP_SECRET_ROOM_TOKEN")
    );

    state.clear_and_zeroize();
    assert!(state.link.key.is_empty());
    assert!(state.error_message.is_none());
    assert!(state.browser_fallback_url.is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn forward_room_join_ipc_routes_via_owod_falls_back_to_room_sock_and_fails_closed()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    use super::webviews::forward_room_join_ipc;

    let temp_dir = std::env::temp_dir().join(format!("rji-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir)?;
    std::fs::set_permissions(&temp_dir, std::fs::Permissions::from_mode(0o700))?;
    let temp_dir = std::fs::canonicalize(&temp_dir)?;

    let link = owo_mux_core::parse_owo_room_join_url(
        "owo://room/join?host=relay.owo.dev&id=room-77&k=SUPER_SECRET_KEY_77",
    )?;

    let missing_owod = temp_dir.join("m1.sock");
    let missing_room = temp_dir.join("m2.sock");
    let offline_err = forward_room_join_ipc(&link, Some(&missing_owod), Some(&missing_room));
    let offline_err = match offline_err {
        Ok(()) => return Err("expected offline fallback error".into()),
        Err(err) => err,
    };
    assert!(
        matches!(offline_err, RoomJoinIpcError::Offline(_)),
        "expected Offline, got {offline_err:?}"
    );
    assert!(!offline_err.message().contains("SUPER_SECRET_KEY_77"));

    let insecure_room = temp_dir.join("bad.sock");
    let _insecure_listener = std::os::unix::net::UnixListener::bind(&insecure_room)?;
    std::fs::set_permissions(&insecure_room, std::fs::Permissions::from_mode(0o644))?;
    let sec_err = forward_room_join_ipc(&link, Some(&missing_owod), Some(&insecure_room));
    let sec_err = match sec_err {
        Ok(()) => return Err("expected 0644 socket to fail closed".into()),
        Err(err) => err,
    };
    assert!(matches!(sec_err, RoomJoinIpcError::SecurityRejected(_)));
    assert!(!sec_err.message().contains("SUPER_SECRET_KEY_77"));

    type RoomJoinServerHandle =
        std::thread::JoinHandle<Result<(String, String, String, String), String>>;
    let serve_one_room_join =
        |sock_path: PathBuf| -> Result<RoomJoinServerHandle, Box<dyn std::error::Error>> {
            let listener = std::os::unix::net::UnixListener::bind(&sock_path)?;
            std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;
            Ok(std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().map_err(|e| e.to_string())?;
                let hello = owo_ctl::read_frame(&mut stream, owo_ctl::MAX_FRAME_BYTES)
                    .map_err(|e| e.to_string())?;
                let hello_id = match hello {
                    owo_ctl::Envelope::Req { id, method, .. } if method == "hello" => id,
                    other => return Err(format!("expected hello req, got {other:?}")),
                };
                let hello_res = owo_ctl::HelloResult {
                    protocol: owo_ctl::PROTOCOL_NAME.to_string(),
                    negotiated_protocol_version: owo_ctl::PROTOCOL_VERSION,
                    server_protocol_version: owo_ctl::PROTOCOL_VERSION,
                    server_min_protocol_version: owo_ctl::MIN_PROTOCOL_VERSION,
                    protocol_compat: Some(owo_ctl::ProtocolCompat::Current),
                    daemon_version: "0.1.0".to_string(),
                    session_id: "ses_0123456789abcdef".to_string(),
                    max_frame_bytes: owo_ctl::MAX_FRAME_BYTES as u32,
                    ping_interval_ms: owo_ctl::PING_INTERVAL_MS,
                    idle_timeout_ms: 60_000,
                    capabilities: Vec::new(),
                    snapshot: owo_ctl::HelloSnapshot {
                        theme_preset: owo_ctl::ThemePreset::Midnight,
                        config_rev: 1,
                    },
                };
                let hello_map = match serde_json::to_value(hello_res).map_err(|e| e.to_string())? {
                    serde_json::Value::Object(m) => m,
                    _ => return Err("hello result must be object".into()),
                };
                owo_ctl::write_frame(
                    &mut stream,
                    &owo_ctl::Envelope::ResOk {
                        id: hello_id,
                        result: hello_map,
                    },
                    owo_ctl::MAX_FRAME_BYTES,
                )
                .map_err(|e| e.to_string())?;

                let invoke = owo_ctl::read_frame(&mut stream, owo_ctl::MAX_FRAME_BYTES)
                    .map_err(|e| e.to_string())?;
                let (req_id, params) = match invoke {
                    owo_ctl::Envelope::Req { id, method, params }
                        if method == "command.invoke" =>
                    {
                        (id, params)
                    }
                    other => return Err(format!("expected command.invoke req, got {other:?}")),
                };
                let cmd = params
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = params
                    .get("arguments")
                    .and_then(serde_json::Value::as_object)
                    .ok_or_else(|| "missing arguments object".to_string())?;
                let host = args
                    .get("host")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let room_id = args
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let key = args
                    .get("k")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();

                let mut res_map = serde_json::Map::new();
                res_map.insert("ok".into(), serde_json::Value::Bool(true));
                owo_ctl::write_frame(
                    &mut stream,
                    &owo_ctl::Envelope::ResOk {
                        id: req_id,
                        result: res_map,
                    },
                    owo_ctl::MAX_FRAME_BYTES,
                )
                .map_err(|e| e.to_string())?;
                Ok((cmd, host, room_id, key))
            }))
        };

    let owod_sock = temp_dir.join("owod.sock");
    let owod_server = serve_one_room_join(owod_sock.clone())?;
    forward_room_join_ipc(&link, Some(&owod_sock), Some(&missing_room))
        .map_err(|err| err.message().to_string())?;
    let (cmd, host, room_id, key) = owod_server
        .join()
        .map_err(|_| "owod server panicked")?
        .map_err(|e| format!("owod server error: {e}"))?;
    assert_eq!(cmd, "room.join");
    assert_eq!(host, "relay.owo.dev");
    assert_eq!(room_id, "room-77");
    assert_eq!(key, "SUPER_SECRET_KEY_77");

    let room_sock = temp_dir.join("room.sock");
    let room_server = serve_one_room_join(room_sock.clone())?;
    forward_room_join_ipc(&link, Some(&missing_owod), Some(&room_sock))
        .map_err(|err| err.message().to_string())?;
    let (cmd2, host2, room_id2, key2) = room_server
        .join()
        .map_err(|_| "room server panicked")?
        .map_err(|e| format!("room server error: {e}"))?;
    assert_eq!(cmd2, "room.join");
    assert_eq!(host2, "relay.owo.dev");
    assert_eq!(room_id2, "room-77");
    assert_eq!(key2, "SUPER_SECRET_KEY_77");

    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(())
}

#[test]
fn cmd_r_refresh_dirty_mask_always_includes_status_bar() {
    let unchanged_tracking = refresh_all_panel_dirty_mask(false);
    assert!(unchanged_tracking.contains(PanelDirtyMask::STATUS_BAR));
    assert!(!unchanged_tracking.contains(PanelDirtyMask::SIDEBAR));
    assert!(!unchanged_tracking.contains(PanelDirtyMask::RIGHT_DRAWER));

    let changed_tracking = refresh_all_panel_dirty_mask(true);
    assert!(changed_tracking.contains(PanelDirtyMask::STATUS_BAR));
    assert!(changed_tracking.contains(PanelDirtyMask::SIDEBAR));
    assert!(changed_tracking.contains(PanelDirtyMask::RIGHT_DRAWER));
}

#[test]
fn status_bar_poll_sync_plan_bypasses_skip_and_throttle_on_forced_reload() {
    let throttle = Some(Duration::from_secs(4));
    assert_eq!(
        plan_status_bar_poll_sync(false, true, true, false, throttle),
        StatusBarPollSyncPlan::SkipUnchanged
    );
    assert_eq!(
        plan_status_bar_poll_sync(false, true, false, false, throttle),
        StatusBarPollSyncPlan::StartAfterDelay(Duration::from_secs(4))
    );
    assert_eq!(
        plan_status_bar_poll_sync(true, true, true, false, throttle),
        StatusBarPollSyncPlan::StartImmediate
    );
    assert_eq!(
        plan_status_bar_poll_sync(false, true, true, true, throttle),
        StatusBarPollSyncPlan::StartImmediate
    );
    assert_eq!(
        plan_status_bar_poll_sync(false, false, false, false, Some(Duration::ZERO)),
        StatusBarPollSyncPlan::StartImmediate
    );
}

#[test]
fn invalidate_status_bar_reload_caches_clears_active_host_and_session_staleness_only() {
    let local = HostId::new("local");
    let remote = HostId::new("remote");
    let s1 = SessionId::new(1);
    let s2 = SessionId::new(2);
    let interval = Duration::from_millis(STATUS_BAR_USAGE_REFRESH_INTERVAL_MS);
    let now = Instant::now();

    let mut usage_by_host = BTreeMap::new();
    CachedHostUsage::record_success(
        &mut usage_by_host,
        (local.clone(), QuotaProvider::Claude),
        UsageCacheState::Missing,
        1_700_000_000,
        now,
    );
    CachedHostUsage::record_success(
        &mut usage_by_host,
        (local.clone(), QuotaProvider::Codex),
        UsageCacheState::Missing,
        1_700_000_000,
        now,
    );
    CachedHostUsage::record_success(
        &mut usage_by_host,
        (remote.clone(), QuotaProvider::Claude),
        UsageCacheState::Missing,
        1_700_000_000,
        now,
    );

    let mut agent_context_polled_at = HashMap::from([(s1, now), (s2, now)]);
    let mtime = Some(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(42));
    let mut claude_hook_seen_by_session = HashMap::from([(s1, (7, 3, 1, mtime)), (s2, (9, 4, 2, mtime))]);
    let mut last_claude_hook_poll_ms = 999_u64;

    invalidate_status_bar_reload_caches(
        StatusBarReloadTarget {
            active_host_id: &local,
            active_session_id: Some(s1),
            expire_host_usage_throttle: true,
        },
        StatusBarReloadCaches {
            usage_by_host: &mut usage_by_host,
            agent_context_polled_at: &mut agent_context_polled_at,
            claude_hook_seen_by_session: &mut claude_hook_seen_by_session,
            last_claude_hook_poll_ms: &mut last_claude_hook_poll_ms,
        },
        now,
        interval,
    );

    assert_eq!(
        usage_by_host
            .get(&(local.clone(), QuotaProvider::Claude))
            .and_then(|entry| entry.remaining_throttle_delay(interval, now)),
        None
    );
    assert_eq!(
        usage_by_host
            .get(&(local.clone(), QuotaProvider::Codex))
            .and_then(|entry| entry.remaining_throttle_delay(interval, now)),
        None
    );
    assert!(
        usage_by_host
            .get(&(remote.clone(), QuotaProvider::Claude))
            .and_then(|entry| entry.remaining_throttle_delay(interval, now))
            .is_some()
    );
    assert!(!agent_context_polled_at.contains_key(&s1));
    assert!(agent_context_polled_at.contains_key(&s2));
    assert_eq!(claude_hook_seen_by_session.get(&s1), Some(&(7, 3, 1, None)));
    assert_eq!(claude_hook_seen_by_session.get(&s2), Some(&(9, 4, 2, mtime)));
    assert_eq!(last_claude_hook_poll_ms, 0);

    invalidate_status_bar_reload_caches(
        StatusBarReloadTarget {
            active_host_id: &remote,
            active_session_id: Some(s2),
            expire_host_usage_throttle: false,
        },
        StatusBarReloadCaches {
            usage_by_host: &mut usage_by_host,
            agent_context_polled_at: &mut agent_context_polled_at,
            claude_hook_seen_by_session: &mut claude_hook_seen_by_session,
            last_claude_hook_poll_ms: &mut last_claude_hook_poll_ms,
        },
        now,
        interval,
    );
    assert!(
        usage_by_host
            .get(&(remote, QuotaProvider::Claude))
            .and_then(|entry| entry.remaining_throttle_delay(interval, now))
            .is_some()
    );
    assert!(!agent_context_polled_at.contains_key(&s2));
}
