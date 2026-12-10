use owo_mux_core::{
    BuddyId, DEFAULT_TOAST_AUTO_DISMISS_SECS, DetectedAgentKind, HostId,
    MAX_TOAST_AUTO_DISMISS_SECS, MAX_VISIBLE_TOASTS, MIN_TOAST_AUTO_DISMISS_SECS,
    NotificationSettings, Session, SessionId, SessionStatus, SessionTelemetry, SimBellPlayer,
    ThemeColors, ThemePreset, ToastAction, ToastActionButton, ToastCenter, ToastClickOutcome,
    ToastKind, ToastRequest, clamp_toast_auto_dismiss_secs, resolve_toast_accent_color,
    step_toast_auto_dismiss_secs,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn make_session(id: u64, title: &str, status: SessionStatus, unread_attention: bool) -> Session {
    Session {
        id: SessionId::new(id),
        title: title.into(),
        host_id: HostId::new("local"),
        working_directory: Some("/workspace/demo".into()),
        status,
        indicator: owo_mux_core::SessionIndicator::None,
        share_mode: owo_mux_core::SessionShareMode::None,
        error_message: None,
        buddy_id: BuddyId::new(id),
        linked_ticket_id: None,
        unread_attention,
        telemetry: SessionTelemetry::default(),
        detected_agent: DetectedAgentKind::Shell,
        agent_session_id: None,
        agent_profile: None,
        folder_id: None,
        external_app: None,
        adopted_prior_title: None,
        webview: None,
        built_in_webview: None,
        user_named: false,
        is_helper: false,
        pty_exited: false,
    }
}

#[test]
fn notification_settings_defaults_clamping_and_color_resolution() {
    let defaults = NotificationSettings::default();
    assert!(defaults.toast_enabled);
    assert!(defaults.bell_enabled);
    assert!(defaults.auto_dismiss);
    assert_eq!(defaults.auto_dismiss_secs, DEFAULT_TOAST_AUTO_DISMISS_SECS);
    assert_eq!(DEFAULT_TOAST_AUTO_DISMISS_SECS, 6);
    assert_eq!(MIN_TOAST_AUTO_DISMISS_SECS, 2);
    assert_eq!(MAX_TOAST_AUTO_DISMISS_SECS, 60);
    assert!(defaults.notify_on_attention);
    assert!(defaults.notify_on_error);
    assert!(defaults.notify_on_info);
    assert_eq!(defaults.toast_info_color, None);
    assert_eq!(defaults.toast_attention_color, None);
    assert_eq!(defaults.toast_error_color, None);
    assert_eq!(defaults.toast_success_color, None);

    assert_eq!(clamp_toast_auto_dismiss_secs(0), 2);
    assert_eq!(clamp_toast_auto_dismiss_secs(1), 2);
    assert_eq!(clamp_toast_auto_dismiss_secs(2), 2);
    assert_eq!(clamp_toast_auto_dismiss_secs(6), 6);
    assert_eq!(clamp_toast_auto_dismiss_secs(60), 60);
    assert_eq!(clamp_toast_auto_dismiss_secs(61), 60);
    assert_eq!(clamp_toast_auto_dismiss_secs(u64::MAX), 60);

    assert_eq!(step_toast_auto_dismiss_secs(2, -1), 2);
    assert_eq!(step_toast_auto_dismiss_secs(6, 1), 7);
    assert_eq!(step_toast_auto_dismiss_secs(60, 5), 60);
    assert_eq!(step_toast_auto_dismiss_secs(10, i64::MIN), 2);

    let colors = ThemeColors::from_preset(ThemePreset::Nord);
    assert_eq!(
        resolve_toast_accent_color(&defaults, ToastKind::Info, colors),
        colors.border_accent
    );
    assert_eq!(
        resolve_toast_accent_color(&defaults, ToastKind::NeedsAttention, colors),
        colors.status_attention
    );
    assert_eq!(
        resolve_toast_accent_color(&defaults, ToastKind::Error, colors),
        colors.status_error
    );
    assert_eq!(
        resolve_toast_accent_color(&defaults, ToastKind::Success, colors),
        colors.status_running
    );

    let overridden = NotificationSettings {
        toast_info_color: Some(0x112233),
        toast_attention_color: Some(0x445566),
        toast_error_color: Some(0x778899),
        toast_success_color: Some(0xAABBCC),
        ..defaults
    };
    assert_eq!(
        resolve_toast_accent_color(&overridden, ToastKind::Info, colors),
        0x112233
    );
    assert_eq!(
        resolve_toast_accent_color(&overridden, ToastKind::NeedsAttention, colors),
        0x445566
    );
    assert_eq!(
        resolve_toast_accent_color(&overridden, ToastKind::Error, colors),
        0x778899
    );
    assert_eq!(
        resolve_toast_accent_color(&overridden, ToastKind::Success, colors),
        0xAABBCC
    );
}

#[test]
fn toast_center_enforces_max_visible_cap_dedupe_and_auto_dismiss_deadlines() -> TestResult {
    assert_eq!(MAX_VISIBLE_TOASTS, 4);

    let settings = NotificationSettings::default();
    let mut bell = SimBellPlayer::new();
    let mut center = ToastCenter::new();
    assert_eq!(center.next_deadline_ms(), None);

    let first = center.push(
        ToastRequest::new(ToastKind::Info, "Info 1").with_dedupe_key("info-1"),
        &settings,
        1_000,
        &mut bell,
    );
    assert!(first.shown);
    assert!(!first.bell_played);
    assert_eq!(center.next_deadline_ms(), Some(7_000));

    let deduped = center.push(
        ToastRequest::new(ToastKind::Info, "Info 1 updated").with_dedupe_key("info-1"),
        &settings,
        2_000,
        &mut bell,
    );
    assert!(deduped.shown);
    assert_eq!(deduped.toast_id, first.toast_id);
    assert_eq!(center.toasts().len(), 1);
    assert_eq!(center.toasts()[0].title, "Info 1 updated");
    assert_eq!(center.next_deadline_ms(), Some(8_000));

    for idx in 2..=5 {
        let pushed = center.push(
            ToastRequest::new(ToastKind::Info, format!("Info {idx}")),
            &settings,
            2_000 + idx * 100,
            &mut bell,
        );
        assert!(pushed.shown);
    }

    assert_eq!(center.toasts().len(), MAX_VISIBLE_TOASTS);
    let titles: Vec<&str> = center.toasts().iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, vec!["Info 2", "Info 3", "Info 4", "Info 5"]);
    assert_eq!(center.next_deadline_ms(), Some(8_200));

    assert!(!center.prune_expired(8_199));
    assert_eq!(center.toasts().len(), 4);

    assert!(center.prune_expired(8_200));
    assert_eq!(center.toasts().len(), 3);
    assert_eq!(center.next_deadline_ms(), Some(8_300));

    assert!(center.prune_expired(10_000));
    assert!(center.toasts().is_empty());
    assert_eq!(center.next_deadline_ms(), None);
    assert!(bell.played_kinds().is_empty());
    Ok(())
}

#[test]
fn toast_center_click_to_dismiss_mode_stays_at_zero_hz_idle_until_dismissed() {
    let mut settings = NotificationSettings {
        auto_dismiss: false,
        ..NotificationSettings::default()
    };
    let mut bell = SimBellPlayer::new();
    let mut center = ToastCenter::new();

    let pushed = center.push(
        ToastRequest::new(ToastKind::Error, "Remote host unreachable")
            .with_action(ToastActionButton::configure_settings()),
        &settings,
        5_000,
        &mut bell,
    );
    assert!(pushed.shown);
    assert_eq!(center.next_deadline_ms(), None);
    assert!(!center.prune_expired(999_999));
    assert_eq!(center.toasts().len(), 1);

    settings.auto_dismiss = true;
    settings.auto_dismiss_secs = 4;
    assert!(center.on_settings_updated(&settings, 10_000));
    assert_eq!(center.next_deadline_ms(), Some(14_000));

    settings.auto_dismiss = false;
    assert!(center.on_settings_updated(&settings, 11_000));
    assert_eq!(center.next_deadline_ms(), None);
}

#[test]
fn toast_center_routes_click_to_focus_dismiss_and_configure_action() -> TestResult {
    let settings = NotificationSettings::default();
    let mut bell = SimBellPlayer::new();
    let mut center = ToastCenter::new();

    let attn = center.push(
        ToastRequest::needs_attention(SessionId::new(7), "agent-alpha", Some("devbox".into())),
        &settings,
        1_000,
        &mut bell,
    );
    let attn_id = attn.toast_id.ok_or("expected attention toast id")?;
    assert!(attn.bell_played);
    assert_eq!(bell.played_kinds(), &[ToastKind::NeedsAttention]);

    let host_err = center.push(
        ToastRequest::new(ToastKind::Error, "Host devbox offline")
            .with_action(ToastActionButton::configure_settings()),
        &settings,
        1_100,
        &mut bell,
    );
    let err_id = host_err.toast_id.ok_or("expected error toast id")?;

    let info = center.push(
        ToastRequest::new(ToastKind::Info, "Saved layout"),
        &settings,
        1_200,
        &mut bell,
    );
    let info_id = info.toast_id.ok_or("expected info toast id")?;

    assert_eq!(
        center.click_toast(attn_id),
        Some(ToastClickOutcome::FocusSession(SessionId::new(7)))
    );
    assert_eq!(center.toasts().len(), 2);

    assert_eq!(
        center.trigger_toast_action(err_id),
        Some(ToastClickOutcome::OpenSettings)
    );
    assert_eq!(center.toasts().len(), 1);

    assert!(center.dismiss(info_id));
    assert!(center.toasts().is_empty());
    assert_eq!(center.click_toast(info_id), None);
    assert_eq!(
        ToastActionButton::configure_settings().action,
        ToastAction::OpenSettings
    );
    Ok(())
}

#[test]
fn toast_center_routes_lid_sleep_override_micro_approval_action() -> TestResult {
    let settings = NotificationSettings::default();
    let mut bell = SimBellPlayer::new();
    let mut center = ToastCenter::new();
    let pushed = center.push(
        ToastRequest::new(
            ToastKind::NeedsAttention,
            "Keep the Mac awake with the lid closed?",
        )
        .with_action(ToastActionButton::new(
            "Allow (admin)",
            ToastAction::ApproveLidSleepOverride,
        )),
        &settings,
        1_000,
        &mut bell,
    );
    let id = pushed.toast_id.ok_or("expected approval toast id")?;
    assert_eq!(
        ToastAction::ApproveLidSleepOverride.as_str(),
        "approve_lid_sleep_override"
    );
    assert_eq!(
        center.trigger_toast_action(id),
        Some(ToastClickOutcome::ApproveLidSleepOverride)
    );
    assert!(center.toasts().is_empty());
    let enable = center
        .push(
            ToastRequest::new(ToastKind::NeedsAttention, "Enable OwO status line").with_action(
                ToastActionButton::new("Enable", ToastAction::EnableStatusLine),
            ),
            &settings,
            2_000,
            &mut bell,
        )
        .toast_id
        .ok_or("expected status line toast id")?;
    assert_eq!(
        center.trigger_toast_action(enable),
        Some(ToastClickOutcome::EnableStatusLine)
    );
    let rename_action = ToastAction::SendRenameSlashCommand {
        session_id: SessionId::new(9),
        title: "Fix auth flow".to_string(),
    };
    assert_eq!(rename_action.as_str(), "send_rename_slash_command");
    let rename_toast = center
        .push(
            ToastRequest::new(ToastKind::Info, "Sync Claude name?")
                .with_body("/rename Fix auth flow")
                .with_action(ToastActionButton::new("Send /rename", rename_action)),
            &settings,
            3_000,
            &mut bell,
        )
        .toast_id
        .ok_or("expected rename sync toast id")?;
    assert_eq!(
        center.trigger_toast_action(rename_toast),
        Some(ToastClickOutcome::SendRenameSlashCommand {
            session_id: SessionId::new(9),
            title: "Fix auth flow".to_string(),
        })
    );
    Ok(())
}

#[test]
fn toast_center_respects_category_toggles_and_audio_only_bell_mode() {
    let mut bell = SimBellPlayer::new();
    let mut center = ToastCenter::new();

    let audio_only = NotificationSettings {
        toast_enabled: false,
        bell_enabled: true,
        ..NotificationSettings::default()
    };
    let outcome = center.push(
        ToastRequest::new(ToastKind::Success, "Ticket #42 completed"),
        &audio_only,
        1_000,
        &mut bell,
    );
    assert!(!outcome.shown);
    assert!(outcome.suppressed_toast);
    assert!(outcome.bell_played);
    assert!(center.toasts().is_empty());
    assert_eq!(bell.played_kinds(), &[ToastKind::Success]);

    let muted_attention = NotificationSettings {
        notify_on_attention: false,
        ..NotificationSettings::default()
    };
    let suppressed = center.push(
        ToastRequest::needs_attention(SessionId::new(2), "beta", None),
        &muted_attention,
        2_000,
        &mut bell,
    );
    assert!(!suppressed.shown);
    assert!(!suppressed.bell_played);
    assert_eq!(bell.played_kinds().len(), 1);

    let muted_error = NotificationSettings {
        notify_on_error: false,
        ..NotificationSettings::default()
    };
    let err_out = center.push(
        ToastRequest::new(ToastKind::Error, "Boom"),
        &muted_error,
        2_500,
        &mut bell,
    );
    assert!(!err_out.shown);

    let muted_bell = NotificationSettings {
        bell_enabled: false,
        ..NotificationSettings::default()
    };
    let visual_only = center.push(
        ToastRequest::needs_attention(SessionId::new(3), "gamma", None),
        &muted_bell,
        3_000,
        &mut bell,
    );
    assert!(visual_only.shown);
    assert!(!visual_only.bell_played);
    assert_eq!(bell.played_kinds().len(), 1);
}

#[test]
fn toast_center_session_attention_tracker_dedupes_and_clears_on_focus() {
    let settings = NotificationSettings::default();
    let mut bell = SimBellPlayer::new();
    let mut center = ToastCenter::new();

    let running = vec![
        make_session(1, "alpha", SessionStatus::Running, false),
        make_session(2, "beta", SessionStatus::Running, false),
    ];
    assert!(!center.sync_session_attention_transitions(&running, &settings, 1_000, &mut bell));
    assert!(center.toasts().is_empty());

    let beta_attention = vec![
        make_session(1, "alpha", SessionStatus::Running, false),
        make_session(2, "beta", SessionStatus::NeedsAttention, true),
    ];
    assert!(center.sync_session_attention_transitions(
        &beta_attention,
        &settings,
        2_000,
        &mut bell
    ));
    assert_eq!(center.toasts().len(), 1);
    assert_eq!(center.toasts()[0].session_id, Some(SessionId::new(2)));
    assert_eq!(bell.played_kinds(), &[ToastKind::NeedsAttention]);

    assert!(!center.sync_session_attention_transitions(
        &beta_attention,
        &settings,
        2_500,
        &mut bell
    ));
    assert_eq!(bell.played_kinds().len(), 1);

    let toast_id = center.toasts()[0].id;
    assert!(center.dismiss(toast_id));
    assert!(!center.sync_session_attention_transitions(
        &beta_attention,
        &settings,
        3_000,
        &mut bell
    ));
    assert!(center.toasts().is_empty());
    assert_eq!(bell.played_kinds().len(), 1);

    let beta_focused = vec![
        make_session(1, "alpha", SessionStatus::Running, false),
        make_session(2, "beta", SessionStatus::NeedsAttention, false),
    ];
    assert!(!center.sync_session_attention_transitions(&beta_focused, &settings, 3_500, &mut bell));

    assert!(center.sync_session_attention_transitions(
        &beta_attention,
        &settings,
        4_000,
        &mut bell
    ));
    assert_eq!(center.toasts().len(), 1);
    assert_eq!(bell.played_kinds().len(), 2);

    assert!(center.sync_session_attention_transitions(&beta_focused, &settings, 4_500, &mut bell));
    assert!(center.toasts().is_empty());
}

#[test]
fn toast_center_dedupe_moves_refreshed_toast_to_newest_honors_toast_disabled_and_prunes_on_settings_shrink()
-> TestResult {
    let settings = NotificationSettings::default();
    let mut bell = SimBellPlayer::new();
    let mut center = ToastCenter::new();

    let first = center.push(
        ToastRequest::new(ToastKind::Info, "Keyed 1").with_dedupe_key("k1"),
        &settings,
        1_000,
        &mut bell,
    );
    let first_id = first.toast_id.ok_or("expected first toast id")?;
    for idx in 2..=4 {
        let _ = center.push(
            ToastRequest::new(ToastKind::Info, format!("Item {idx}")),
            &settings,
            1_000 + idx * 100,
            &mut bell,
        );
    }

    let refreshed = center.push(
        ToastRequest::new(ToastKind::Info, "Keyed 1 refreshed").with_dedupe_key("k1"),
        &settings,
        2_000,
        &mut bell,
    );
    assert_eq!(refreshed.toast_id, Some(first_id));
    assert_eq!(
        center.toasts().last().map(|t| t.id),
        Some(first_id),
        "refreshed dedupe toast must move to newest position"
    );

    let _ = center.push(
        ToastRequest::new(ToastKind::Info, "Item 5"),
        &settings,
        2_100,
        &mut bell,
    );
    let titles: Vec<&str> = center.toasts().iter().map(|t| t.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["Item 3", "Item 4", "Keyed 1 refreshed", "Item 5"]
    );

    let audio_only = NotificationSettings {
        toast_enabled: false,
        bell_enabled: true,
        ..settings
    };
    let suppressed = center.push(
        ToastRequest::new(ToastKind::Success, "Keyed 1 audio").with_dedupe_key("k1"),
        &audio_only,
        2_200,
        &mut bell,
    );
    assert!(!suppressed.shown);
    assert!(suppressed.suppressed_toast);
    assert!(suppressed.bell_played);

    let shorter = NotificationSettings {
        auto_dismiss_secs: 2,
        ..settings
    };
    assert!(center.on_settings_updated(&shorter, 4_050));
    let remaining_titles: Vec<&str> = center.toasts().iter().map(|t| t.title.as_str()).collect();
    assert_eq!(remaining_titles, vec!["Item 5"]);
    Ok(())
}
