use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    AuditLogReadOutcome, AuditUrgency, DAILY_AUDIT_STRATEGIES, MAX_AUDIT_LOG_FILE_BYTES, RepoSlug,
    SessionTelemetry, StatusBarInput, StatusBarSettings, UsageCacheState,
    audit_log_candidate_paths, audit_log_candidate_slugs, build_daily_audit_nudge_prompt,
    build_remote_daily_audit_script, build_remote_daily_audit_script_for_cwd,
    civil_date_to_days_since_epoch, classify_audit_urgency, days_since_epoch_to_civil_date,
    format_iso_ymd, is_valid_audit_slug, is_valid_civil_date, parse_daily_audit_log,
    parse_iso_ymd, parse_remote_daily_audit_output, project_status_bar,
    project_status_bar_audit_pill, read_local_audit_log_from_env, resolve_audit_log_path,
    sanitize_audit_slug,
};

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(prefix: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "owo-mux-daily-audit-{prefix}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn civil_date_math_handles_leap_years_centuries_and_month_rollovers()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(civil_date_to_days_since_epoch(1970, 1, 1), Some(0));
    assert_eq!(days_since_epoch_to_civil_date(0), (1970, 1, 1));
    assert_eq!(civil_date_to_days_since_epoch(1970, 1, 2), Some(1));
    assert_eq!(civil_date_to_days_since_epoch(1969, 12, 31), Some(-1));

    assert!(is_valid_civil_date(2024, 2, 29));
    assert!(!is_valid_civil_date(2025, 2, 29));
    assert!(!is_valid_civil_date(1900, 2, 29));
    assert!(is_valid_civil_date(2000, 2, 29));
    assert!(!is_valid_civil_date(2026, 4, 31));
    assert!(!is_valid_civil_date(2026, 0, 10));
    assert!(!is_valid_civil_date(2026, 13, 1));
    assert!(!is_valid_civil_date(2026, 1, 0));

    let feb28_leap =
        civil_date_to_days_since_epoch(2024, 2, 28).ok_or("expected valid leap date")?;
    let mar1_leap =
        civil_date_to_days_since_epoch(2024, 3, 1).ok_or("expected valid march date")?;
    assert_eq!(mar1_leap - feb28_leap, 2);

    let feb28_common =
        civil_date_to_days_since_epoch(2025, 2, 28).ok_or("expected valid common date")?;
    let mar1_common =
        civil_date_to_days_since_epoch(2025, 3, 1).ok_or("expected valid march date")?;
    assert_eq!(mar1_common - feb28_common, 1);

    let dec31 = civil_date_to_days_since_epoch(2025, 12, 31).ok_or("expected valid dec 31")?;
    let jan1 = civil_date_to_days_since_epoch(2026, 1, 1).ok_or("expected valid jan 1")?;
    assert_eq!(jan1 - dec31, 1);

    for (y, m, d) in [
        (1970, 1, 1),
        (1999, 12, 31),
        (2000, 2, 29),
        (2024, 2, 29),
        (2026, 4, 15),
        (2026, 12, 31),
    ] {
        let days = civil_date_to_days_since_epoch(y, m, d).ok_or("expected valid date")?;
        assert_eq!(days_since_epoch_to_civil_date(days), (y, m, d));
    }

    assert_eq!(parse_iso_ymd("2026-04-10"), Some((2026, 4, 10)));
    assert_eq!(parse_iso_ymd("2024-02-29"), Some((2024, 2, 29)));
    assert_eq!(parse_iso_ymd("2025-02-29"), None);
    assert_eq!(parse_iso_ymd("2026-4-10"), None);
    assert_eq!(parse_iso_ymd("2026-04-10-extra"), None);
    assert_eq!(format_iso_ymd((2026, 4, 9)), "2026-04-09");
    Ok(())
}

#[test]
fn slug_sanitization_rejects_traversal_slashes_and_control_chars() {
    assert_eq!(
        sanitize_audit_slug("acme-widget"),
        Some("acme-widget".to_string())
    );
    assert_eq!(
        sanitize_audit_slug("OwO-Workshop-owo-mux"),
        Some("OwO-Workshop-owo-mux".to_string())
    );
    assert_eq!(sanitize_audit_slug("../etc/passwd"), None);
    assert_eq!(sanitize_audit_slug("acme/widget"), None);
    assert_eq!(sanitize_audit_slug("acme\\widget"), None);
    assert_eq!(sanitize_audit_slug("acme..widget"), None);
    assert_eq!(sanitize_audit_slug(".."), None);
    assert_eq!(sanitize_audit_slug("."), None);
    assert_eq!(sanitize_audit_slug("acme\nwidget"), None);
    assert_eq!(sanitize_audit_slug("acme\0widget"), None);
    assert_eq!(sanitize_audit_slug(""), None);

    assert!(is_valid_audit_slug("acme-widget_1.0"));
    assert!(!is_valid_audit_slug("../bad"));
    assert!(!is_valid_audit_slug(".leading-dot"));
    assert!(!is_valid_audit_slug("trailing-dot."));
    assert!(!is_valid_audit_slug("bad;rm -rf /"));
    assert!(!is_valid_audit_slug("bad space"));
}

#[test]
fn audit_log_path_resolution_prefers_existing_gh_then_existing_folder_then_gh_default()
-> Result<(), Box<dyn std::error::Error>> {
    let root = make_temp_dir("paths")?;
    let audits_dir = root.join("audits");
    fs::create_dir_all(&audits_dir)?;

    let repo = RepoSlug::parse("acme/widget")?;
    assert_eq!(
        audit_log_candidate_slugs(Some(&repo), Some("local-dir")),
        vec!["acme-widget".to_string(), "local-dir".to_string()]
    );
    assert_eq!(
        audit_log_candidate_slugs(Some(&repo), Some("acme-widget")),
        vec!["acme-widget".to_string()]
    );
    assert_eq!(
        audit_log_candidate_slugs(None, Some("local-only-repo")),
        vec!["local-only-repo".to_string()]
    );

    let candidates = audit_log_candidate_paths(&root, Some(&repo), Some("local-dir"));
    assert_eq!(
        candidates,
        vec![
            audits_dir.join("acme-widget.md"),
            audits_dir.join("local-dir.md"),
        ]
    );

    assert_eq!(
        resolve_audit_log_path(&root, Some(&repo), Some("local-dir")),
        Some(audits_dir.join("acme-widget.md"))
    );

    fs::write(audits_dir.join("local-dir.md"), "## 2026-04-09\n")?;
    assert_eq!(
        resolve_audit_log_path(&root, Some(&repo), Some("local-dir")),
        Some(audits_dir.join("local-dir.md"))
    );

    fs::write(audits_dir.join("acme-widget.md"), "## 2026-04-10\n")?;
    assert_eq!(
        resolve_audit_log_path(&root, Some(&repo), Some("local-dir")),
        Some(audits_dir.join("acme-widget.md"))
    );

    assert_eq!(
        resolve_audit_log_path(&root, None, Some("local-only-repo")),
        Some(audits_dir.join("local-only-repo.md"))
    );

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn parse_daily_audit_log_covers_urgency_thresholds_malformed_dates_and_strategy_rotation() {
    assert_eq!(classify_audit_urgency(Some(0)), AuditUrgency::UpToDate);
    assert_eq!(classify_audit_urgency(None), AuditUrgency::DueSoon);
    assert_eq!(classify_audit_urgency(Some(1)), AuditUrgency::DueSoon);
    assert_eq!(classify_audit_urgency(Some(2)), AuditUrgency::DueSoon);
    assert_eq!(classify_audit_urgency(Some(3)), AuditUrgency::Overdue);
    assert_eq!(classify_audit_urgency(Some(14)), AuditUrgency::Overdue);

    let missing = parse_daily_audit_log(None, (2026, 4, 10));
    assert_eq!(missing.urgency, AuditUrgency::DueSoon);
    assert_eq!(missing.days_since_last_audit, None);
    assert_eq!(missing.last_audit_date, None);
    assert_eq!(missing.recommended_audit, DAILY_AUDIT_STRATEGIES[0]);

    let audited_today = parse_daily_audit_log(
        Some("## 2026-04-10 — clean-slate-audit (daily)\n- All clear.\n"),
        (2026, 4, 10),
    );
    assert_eq!(audited_today.urgency, AuditUrgency::UpToDate);
    assert_eq!(audited_today.days_since_last_audit, Some(0));
    assert_eq!(
        audited_today.last_audit_date.as_deref(),
        Some("2026-04-10")
    );
    assert_eq!(
        audited_today.recommended_audit,
        "improve-codebase-architecture"
    );

    let one_day = parse_daily_audit_log(
        Some("- 2026-04-09 | clean-slate-audit | daily\n"),
        (2026, 4, 10),
    );
    assert_eq!(one_day.urgency, AuditUrgency::DueSoon);
    assert_eq!(one_day.days_since_last_audit, Some(1));
    assert_eq!(one_day.recommended_audit, "improve-codebase-architecture");

    let two_days_month_rollover = parse_daily_audit_log(
        Some("- 2026-02-27 — clean-slate-audit\n"),
        (2026, 3, 1),
    );
    assert_eq!(two_days_month_rollover.urgency, AuditUrgency::DueSoon);
    assert_eq!(two_days_month_rollover.days_since_last_audit, Some(2));

    let three_days_leap_rollover = parse_daily_audit_log(
        Some("- 2024-02-27 — clean-slate-audit\n"),
        (2024, 3, 1),
    );
    assert_eq!(three_days_leap_rollover.urgency, AuditUrgency::Overdue);
    assert_eq!(three_days_leap_rollover.days_since_last_audit, Some(3));

    let malformed_ignored = parse_daily_audit_log(
        Some(
            "invalid 2026-02-30 clean-slate-audit\n\
             invalid 2026-13-01 ponytail-audit\n\
             invalid 20260-04-10 agent-fuzzing\n\
             invalid 2026-04-101 clean-slate-audit\n\
             ## 2026-04-05 — clean-slate-audit\n",
        ),
        (2026, 4, 10),
    );
    assert_eq!(malformed_ignored.urgency, AuditUrgency::Overdue);
    assert_eq!(malformed_ignored.days_since_last_audit, Some(5));
    assert_eq!(
        malformed_ignored.last_audit_date.as_deref(),
        Some("2026-04-05")
    );
    assert_eq!(
        malformed_ignored.recommended_audit,
        "improve-codebase-architecture"
    );

    let all_run_picks_oldest = parse_daily_audit_log(
        Some(
            "- 2026-04-01 clean-slate-audit\n\
             - 2026-04-04 improve-codebase-architecture\n\
             - 2026-04-02 ponytail-audit\n\
             - 2026-04-03 agent-fuzzing\n\
             - 2026-04-06 clean-slate-audit\n",
        ),
        (2026, 4, 10),
    );
    assert_eq!(all_run_picks_oldest.urgency, AuditUrgency::Overdue);
    assert_eq!(all_run_picks_oldest.days_since_last_audit, Some(4));
    assert_eq!(all_run_picks_oldest.recommended_audit, "ponytail-audit");

    let tie_breaks_in_canonical_order = parse_daily_audit_log(
        Some(
            "- 2026-04-02 improve-codebase-architecture\n\
             - 2026-04-02 ponytail-audit\n\
             - 2026-04-05 clean-slate-audit\n\
             - 2026-04-05 agent-fuzzing\n",
        ),
        (2026, 4, 10),
    );
    assert_eq!(
        tie_breaks_in_canonical_order.recommended_audit,
        "improve-codebase-architecture"
    );

    let future_date_clamps_to_zero = parse_daily_audit_log(
        Some("- 2026-04-11 clean-slate-audit\n"),
        (2026, 4, 10),
    );
    assert_eq!(future_date_clamps_to_zero.urgency, AuditUrgency::UpToDate);
    assert_eq!(future_date_clamps_to_zero.days_since_last_audit, Some(0));
}

#[test]
fn audit_pill_projection_and_prompt_builder_match_contract()
-> Result<(), Box<dyn std::error::Error>> {
    let up_to_date = parse_daily_audit_log(
        Some("- 2026-04-10 clean-slate-audit\n"),
        (2026, 4, 10),
    );
    assert_eq!(
        project_status_bar_audit_pill("acme/widget", &up_to_date),
        None
    );

    let never = parse_daily_audit_log(None, (2026, 4, 10));
    assert_eq!(project_status_bar_audit_pill("   ", &never), None);
    let never_pill = project_status_bar_audit_pill("acme/widget", &never)
        .ok_or("expected pill for never-audited repo")?;
    assert_eq!(never_pill.urgency, AuditUrgency::DueSoon);
    assert_eq!(never_pill.days_overdue, None);
    assert_eq!(never_pill.label, "Audit");
    assert_eq!(never_pill.recommended_audit, "clean-slate-audit");
    assert!(never_pill.tooltip.contains("acme/widget"));
    assert!(never_pill.tooltip.contains("Never audited"));
    assert!(never_pill.tooltip.contains("clean-slate-audit"));
    assert!(
        never_pill
            .tooltip
            .contains("Click to nudge active session to run daily audit")
    );

    let overdue = parse_daily_audit_log(
        Some("- 2026-04-06 clean-slate-audit\n"),
        (2026, 4, 10),
    );
    let overdue_pill = project_status_bar_audit_pill("acme/widget", &overdue)
        .ok_or("expected pill for overdue repo")?;
    assert_eq!(overdue_pill.urgency, AuditUrgency::Overdue);
    assert_eq!(overdue_pill.days_overdue, Some(4));
    assert_eq!(overdue_pill.label, "Audit 4d");
    assert_eq!(overdue_pill.last_audit_date.as_deref(), Some("2026-04-06"));
    assert!(overdue_pill.tooltip.contains("4d"));
    assert!(overdue_pill.tooltip.contains("improve-codebase-architecture"));

    let subagent_prompt =
        build_daily_audit_nudge_prompt("acme/widget", "ponytail-audit", Some(4));
    assert!(subagent_prompt.contains("acme/widget"));
    assert!(subagent_prompt.contains("RULE-021"));
    assert!(subagent_prompt.contains("ponytail-audit"));
    assert!(subagent_prompt.contains("subagent"));
    assert!(subagent_prompt.contains("guides/audits.md"));
    assert!(subagent_prompt.contains("RULE-022"));
    assert!(subagent_prompt.contains("RULE-046"));
    assert!(!subagent_prompt.contains('\n'));

    let fuzz_prompt = build_daily_audit_nudge_prompt("acme/widget", "agent-fuzzing", None);
    assert!(fuzz_prompt.contains("agent-fuzzing"));
    assert!(fuzz_prompt.contains("in the driver"));
    assert!(!fuzz_prompt.contains('\n'));

    let default_bar = project_status_bar(&StatusBarInput {
        settings: StatusBarSettings::default(),
        telemetry: SessionTelemetry::default(),
        usage: &UsageCacheState::Missing,
        now_epoch_secs: 1_000,
        keep_alive_enabled: false,
        active_host_label: Some("Local"),
        system_metrics: None,
    })
    .ok_or("expected status bar view")?;
    assert_eq!(default_bar.audit_pill, None);
    Ok(())
}

#[test]
fn local_reader_rejects_symlinks_oversized_files_and_handles_missing_dir()
-> Result<(), Box<dyn std::error::Error>> {
    let root = make_temp_dir("reader")?;
    let home = root.join("home");
    let owo = home.join(".owo");
    let repo = RepoSlug::parse("acme/widget")?;

    assert_eq!(
        read_local_audit_log_from_env(None, &home, Some(&repo), None),
        AuditLogReadOutcome::NoAuditsDir
    );

    let audits_dir = owo.join("audits");
    fs::create_dir_all(&audits_dir)?;
    assert_eq!(
        read_local_audit_log_from_env(None, &home, Some(&repo), None),
        AuditLogReadOutcome::Missing
    );

    let log_path = audits_dir.join("acme-widget.md");
    fs::write(&log_path, "## 2026-04-09 — clean-slate-audit\n")?;
    assert_eq!(
        read_local_audit_log_from_env(None, &home, Some(&repo), None),
        AuditLogReadOutcome::Present("## 2026-04-09 — clean-slate-audit\n".to_string())
    );

    let mixed_case_repo = RepoSlug::parse("Acme-Org/Demo-App")?;
    let mixed_case_path = audits_dir.join("Acme-Org-Demo-App.md");
    fs::write(&mixed_case_path, "## 2026-04-10 — ponytail-audit\n")?;
    assert_eq!(
        read_local_audit_log_from_env(None, &home, Some(&mixed_case_repo), None),
        AuditLogReadOutcome::Present("## 2026-04-10 — ponytail-audit\n".to_string())
    );

    let oversized = "a".repeat(MAX_AUDIT_LOG_FILE_BYTES + 1);
    fs::write(&log_path, oversized)?;
    assert_eq!(
        read_local_audit_log_from_env(None, &home, Some(&repo), None),
        AuditLogReadOutcome::Unreadable
    );

    #[cfg(unix)]
    {
        fs::remove_file(&log_path)?;
        let target = root.join("secret.md");
        fs::write(&target, "## 2026-04-10 — clean-slate-audit\n")?;
        symlink(&target, &log_path)?;
        assert_eq!(
            read_local_audit_log_from_env(None, &home, Some(&repo), None),
            AuditLogReadOutcome::Unreadable
        );
    }

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn remote_daily_audit_script_and_parser_validate_slugs_and_sections()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(build_remote_daily_audit_script(&[]), None);
    assert_eq!(
        build_remote_daily_audit_script(&["../escape".to_string()]),
        None
    );
    assert_eq!(
        build_remote_daily_audit_script(&["bad;whoami".to_string()]),
        None
    );

    let script = build_remote_daily_audit_script(&[
        "acme-widget".to_string(),
        "widget".to_string(),
    ])
    .ok_or("expected valid remote audit script")?;
    assert!(script.contains("'acme-widget'"));
    assert!(script.contains("'widget'"));
    assert!(script.contains("===AUDIT_TODAY==="));
    assert!(script.contains("===AUDIT_LOG==="));
    assert!(script.contains("[ -L "));

    let cwd_script = build_remote_daily_audit_script_for_cwd("/srv/repos/local-tool")
        .ok_or("expected valid cwd remote audit script")?;
    assert!(cwd_script.contains("'/srv/repos/local-tool'"));
    assert!(cwd_script.contains("===AUDIT_REPO_LABEL==="));
    assert_eq!(build_remote_daily_audit_script_for_cwd(""), None);
    assert_eq!(build_remote_daily_audit_script_for_cwd("bad\npath"), None);

    let parsed_present = parse_remote_daily_audit_output(
        "===AUDIT_TODAY===\n2026-04-10\n===AUDIT_REPO_LABEL===\nlocal-tool\n===AUDIT_LOG===\n## 2026-04-07 — ponytail-audit\n",
        (2026, 4, 9),
    );
    assert_eq!(parsed_present.today_ymd, (2026, 4, 10));
    assert_eq!(parsed_present.repo_label.as_deref(), Some("local-tool"));
    assert_eq!(
        parsed_present.outcome,
        AuditLogReadOutcome::Present("## 2026-04-07 — ponytail-audit\n".to_string())
    );

    let parsed_missing = parse_remote_daily_audit_output(
        "===AUDIT_TODAY===\ninvalid\n===AUDIT_LOG===\n__OWO_MUX_AUDIT_MISSING__\n",
        (2026, 4, 9),
    );
    assert_eq!(parsed_missing.today_ymd, (2026, 4, 9));
    assert_eq!(parsed_missing.outcome, AuditLogReadOutcome::Missing);

    let parsed_no_dir = parse_remote_daily_audit_output(
        "===AUDIT_TODAY===\n2026-04-10\n===AUDIT_LOG===\n__OWO_MUX_AUDIT_NO_DIR__\n",
        (2026, 4, 9),
    );
    assert_eq!(parsed_no_dir.outcome, AuditLogReadOutcome::NoAuditsDir);

    let parsed_oversized = parse_remote_daily_audit_output(
        "===AUDIT_TODAY===\n2026-04-10\n===AUDIT_LOG===\n__OWO_MUX_AUDIT_OVERSIZED__\n",
        (2026, 4, 9),
    );
    assert_eq!(parsed_oversized.outcome, AuditLogReadOutcome::Unreadable);
    Ok(())
}
