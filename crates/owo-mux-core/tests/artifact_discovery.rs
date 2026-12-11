#![cfg(feature = "sim")]

use owo_mux_core::{
    ArtifactStreamScanner, CockpitRuntime, ControlCommand, ControlServer, CoreError,
    DiscoveredArtifactKind, DiscoveredArtifactSource, DiscoveredArtifactTarget, Host, HostId,
    MAX_ARTIFACTS_PER_SESSION, MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS, MAX_OSC8_HYPERLINK_BYTES,
    MAX_SAFE_ARTIFACT_FILENAME_CHARS, OscSignalScanner, RawArtifactCandidate, SILENCE_DEBOUNCE_MS,
    SimControlServer, SimSessionBackend, SimTerminalBackend, TELEMETRY_POLL_INTERVAL_MS,
    TerminalEvent, TerminalSize, is_degenerate_artifact_title, line_may_contain_artifact,
    resolve_relative_artifact_path, safe_artifact_filename,
};

type SimRuntime = CockpitRuntime<SimSessionBackend, SimTerminalBackend>;

fn build_sim_terminal(size: TerminalSize) -> Result<SimTerminalBackend, CoreError> {
    Ok(SimTerminalBackend::new(size))
}

fn build_sim_runtime(cols: u16, rows: u16) -> Result<SimRuntime, CoreError> {
    let size = TerminalSize::new(cols, rows, 8, 16)?;
    Ok(CockpitRuntime::new(
        Host::local(HostId::new("local"), "Local"),
        SimSessionBackend::new(),
        size,
        build_sim_terminal,
    ))
}

#[test]
fn osc8_scanner_emits_hyperlinks_caps_at_4kib_and_ignores_closing_or_unsafe_schemes() {
    let mut scanner = OscSignalScanner::new();
    let mut events = Vec::new();

    scanner.feed(
        b"\x1b]8;id=1;https://example.com/docs\x1b\\Docs\x1b]8;;\x1b\\\
          \x1b]8;;file:///home/user/report.html\x07Report\x1b]8;;\x07\
          \x1b]8;;javascript:alert(1)\x1b\\Bad\x1b]8;;\x1b\\",
        &mut events,
    );

    assert_eq!(
        events,
        vec![
            TerminalEvent::HyperlinkDiscovered("https://example.com/docs".into()),
            TerminalEvent::HyperlinkDiscovered("file:///home/user/report.html".into()),
        ]
    );

    events.clear();
    let max_prefix = "https://example.com/";
    let exact_cap = format!(
        "{max_prefix}{}",
        "a".repeat(MAX_OSC8_HYPERLINK_BYTES - max_prefix.len())
    );
    let over_cap = format!("{exact_cap}b");
    let seq = format!("\x1b]8;;{exact_cap}\x1b\\\x1b]8;;{over_cap}\x1b\\");
    scanner.feed(seq.as_bytes(), &mut events);
    assert_eq!(events, vec![TerminalEvent::HyperlinkDiscovered(exact_cap)]);
}

#[test]
fn stream_scanner_is_html_only_rejects_prs_urls_non_html_git_diff_and_root_tails() {
    assert!(!line_may_contain_artifact(
        b"compiling crates/owo-mux-core/src/lib.rs in 1.2s"
    ));
    assert!(!line_may_contain_artifact(b"README.md updated cleanly"));
    assert!(!line_may_contain_artifact(
        b"https://github.com/owo-workshop/owo-mux/pull/133"
    ));
    assert!(!line_may_contain_artifact(b"See https://example.com/app"));
    assert!(!line_may_contain_artifact(b"Running on localhost:5173"));
    assert!(!line_may_contain_artifact(b"Bound 127.0.0.1:8080/health"));
    assert!(!line_may_contain_artifact(b"Saved ./out/diagram.svg"));
    assert!(!line_may_contain_artifact(b"Saved /tmp/preview.png"));
    assert!(!line_may_contain_artifact(b"Saved ../spec.PDF"));
    assert!(!line_may_contain_artifact(b"Saved ./photo.jpg"));
    assert!(!line_may_contain_artifact(b"Saved ./anim.gif"));
    assert!(!line_may_contain_artifact(b"Saved ./banner.webp"));

    assert!(line_may_contain_artifact(
        b"\xF0\x9F\x93\x84 Artifact - Plan"
    ));
    assert!(line_may_contain_artifact(b"   artifact pull devbox"));
    assert!(line_may_contain_artifact(b"Saved ./out/report.html"));
    assert!(line_may_contain_artifact(b"Saved /home/user/page.HTM"));
    assert!(line_may_contain_artifact(b"file:///home/user/report.html"));

    let mut scanner = ArtifactStreamScanner::new();
    let mut found: Vec<RawArtifactCandidate> = Vec::new();
    let stream = concat!(
        "\x1b[32m\u{1F4C4} Artifact - Q4 Audit\x1b[0m\r\n",
        "   open ~/context/artifacts/q4-audit.html\r\n",
        "\u{1F4C4} Artifact - Remote Plan\n",
        "   `artifact pull devbox`\n",
        "\u{1F4C4} Artifact - Backtick Block\n",
        "   `open ~/context/artifacts/backtick.html`\n",
        "\u{1F4C4} Artifact - Quoted File URL\n",
        "   open \"file:///home/user/My%20Quoted.html\"\n",
        "\u{1F4C4} Artifact - Safari Block\n",
        "   open -a Safari /home/user/safari.html\n",
        "\u{1F4C4} Artifact - PR Link\n",
        "   https://github.com/owo-workshop/owo-mux/pull/133\n",
        "\u{1F4C4} Artifact - SVG Block\n",
        "   open ./charts/flow.svg\n",
        "- Artifact - Not an artifact block\n",
        "PR opened: https://github.com/owo-workshop/owo-mux/pull/133\n",
        "Remote HTML URL ignored: https://example.com/docs/report.html\n",
        "Dev server ready at \x1b[1;36mlocalhost:3000/dashboard\x1b[0m and localhost:3000/index.html and 127.0.0.1:8080/report.html and devbox:~/context/artifacts/remote.html.\n",
        "Ignore placeholders: https://... artifact pull <host> ~/.../a.html\n",
        "Ignore code and non-HTML files: src/main.rs /tmp/preview.png [Flow](./charts/flow.svg) ../spec.PDF /tmp/a.jpg /tmp/b.gif /tmp/c.webp file:///home/user/diagram.svg\n",
        "diff --git a/docs/report.html b/docs/report.html\n",
        "--- \"a/docs/sub dir/report.html\"\n",
        "+++ b/docs/report.html\n",
        "Wrapped root tails ignored: /report.html /index.HTM\n",
        "Home env paths: $HOME/context/artifacts/home-report.html ${HOME}/context/artifacts/braced.htm \"$HOME\"/context/artifacts/quoted-home.html\n",
        "Quoted with spaces: \"/home/user/My Reports/q4 audit.html\" and '/workspace/My Plan.HTM' and (\"/home/user/My Reports/paren audit.html\") and out=\"/home/user/My Reports/kv audit.html\",\n",
        "\x1b[1;1H/home/user/csi-row.html\x1b[2;1HReady\x1b[1C/home/user/csi-col.htm\n",
    );
    scanner.feed(stream.as_bytes(), &mut found);

    assert_eq!(found.len(), 14, "found: {found:?}");

    assert_eq!(found[0].source, DiscoveredArtifactSource::ArtifactBlock);
    assert_eq!(found[0].title.as_deref(), Some("Q4 Audit"));
    assert_eq!(found[0].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[0].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/q4-audit.html".into())
    );

    assert_eq!(found[1].source, DiscoveredArtifactSource::ArtifactBlock);
    assert_eq!(found[1].title.as_deref(), Some("Remote Plan"));
    assert_eq!(found[1].kind, DiscoveredArtifactKind::RemotePull);
    assert_eq!(
        found[1].target,
        DiscoveredArtifactTarget::RemotePull {
            host: "devbox".into()
        }
    );

    assert_eq!(found[2].source, DiscoveredArtifactSource::ArtifactBlock);
    assert_eq!(found[2].title.as_deref(), Some("Backtick Block"));
    assert_eq!(
        found[2].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/backtick.html".into())
    );

    assert_eq!(found[3].source, DiscoveredArtifactSource::ArtifactBlock);
    assert_eq!(found[3].title.as_deref(), Some("Quoted File URL"));
    assert_eq!(
        found[3].target,
        DiscoveredArtifactTarget::FilePath("/home/user/My Quoted.html".into())
    );

    assert_eq!(found[4].source, DiscoveredArtifactSource::ArtifactBlock);
    assert_eq!(found[4].title.as_deref(), Some("Safari Block"));
    assert_eq!(
        found[4].target,
        DiscoveredArtifactTarget::FilePath("/home/user/safari.html".into())
    );

    assert_eq!(found[5].source, DiscoveredArtifactSource::Text);
    assert_eq!(found[5].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[5].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/home-report.html".into())
    );

    assert_eq!(found[6].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[6].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/braced.htm".into())
    );

    assert_eq!(found[7].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[7].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/quoted-home.html".into())
    );

    assert_eq!(found[8].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[8].target,
        DiscoveredArtifactTarget::FilePath("/home/user/My Reports/q4 audit.html".into())
    );

    assert_eq!(found[9].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[9].target,
        DiscoveredArtifactTarget::FilePath("/workspace/My Plan.HTM".into())
    );

    assert_eq!(found[10].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[10].target,
        DiscoveredArtifactTarget::FilePath("/home/user/My Reports/paren audit.html".into())
    );

    assert_eq!(found[11].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[11].target,
        DiscoveredArtifactTarget::FilePath("/home/user/My Reports/kv audit.html".into())
    );

    assert_eq!(found[12].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[12].target,
        DiscoveredArtifactTarget::FilePath("/home/user/csi-row.html".into())
    );

    assert_eq!(found[13].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[13].target,
        DiscoveredArtifactTarget::FilePath("/home/user/csi-col.htm".into())
    );
}

#[test]
fn resolves_relative_artifact_paths_and_normalizes_home_env_vars_before_joining_cwd() {
    assert_eq!(
        resolve_relative_artifact_path("./out/report.html", Some("/home/user/repo")),
        "/home/user/repo/out/report.html"
    );
    assert_eq!(
        resolve_relative_artifact_path("../shared/diagram.svg", Some("/home/user/repo/sub")),
        "/home/user/repo/shared/diagram.svg"
    );
    assert_eq!(
        resolve_relative_artifact_path("~/context/artifacts/a.html", Some("/home/user/repo")),
        "~/context/artifacts/a.html"
    );
    assert_eq!(
        resolve_relative_artifact_path("$HOME/context/artifacts/a.html", Some("/home/user/repo")),
        "~/context/artifacts/a.html"
    );
    assert_eq!(
        resolve_relative_artifact_path(
            "${HOME}/context/artifacts/b.htm",
            Some("/workspace/owo-mux")
        ),
        "~/context/artifacts/b.htm"
    );
    assert_eq!(
        resolve_relative_artifact_path("/tmp/direct.pdf", Some("/home/user/repo")),
        "/tmp/direct.pdf"
    );
    assert_eq!(
        resolve_relative_artifact_path("./out/report.html", None),
        "./out/report.html"
    );
}

#[test]
fn runtime_discovers_html_only_uses_stem_titles_ignores_osc8_http_caps_at_64_and_cleans_up_on_close()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(80, 24)?;
    let s1 = runtime.spawn_local_session("agent-1".into(), Some("/home/user/repo".into()))?;
    let s2 = runtime.spawn_local_session("agent-2".into(), None)?;
    runtime.focus_session(s1)?;

    runtime.session_backend_mut().push_output(
        s1,
        b"First /home/user/repo/report.html\nSecond /home/user/repo/other.html\n\x1b]8;;https://github.com/owo-workshop/owo-mux/pull/133\x1b\\PR #133\x1b]8;;\x1b\\\n\x1b]8;;file:///home/user/repo/osc8-page.html\x1b\\Page\x1b]8;;\x1b\\\n".to_vec(),
    )?;
    let outcome = runtime.pump_events_detailed_at(100)?;
    assert!(outcome.chrome_dirty);
    assert_eq!(runtime.active_session_artifact_count(), 3);
    assert_eq!(
        runtime.active_session_artifacts()[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/repo/osc8-page.html".into())
    );
    assert_eq!(runtime.active_session_artifacts()[0].title, "osc8-page");
    assert_eq!(
        runtime.active_session_artifacts()[1].target,
        DiscoveredArtifactTarget::FilePath("/home/user/repo/other.html".into())
    );
    assert_eq!(runtime.active_session_artifacts()[1].title, "other");

    runtime.session_backend_mut().push_output(
        s1,
        "\u{1F4C4} Artifact - Architecture Report\n   open /home/user/repo/report.html\n"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(200)?;

    let items = runtime.active_session_artifacts();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].title, "Architecture Report");
    assert_eq!(items[0].source, DiscoveredArtifactSource::ArtifactBlock);
    assert_eq!(
        items[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/repo/report.html".into())
    );

    let mut batch = String::new();
    for idx in 0..70 {
        batch.push_str(&format!("/home/user/out/item-{idx}.html\n"));
    }
    runtime
        .session_backend_mut()
        .push_output(s2, batch.into_bytes())?;
    runtime.pump_events_detailed_at(300)?;

    assert_eq!(
        runtime.session_artifacts(s2).len(),
        MAX_ARTIFACTS_PER_SESSION
    );
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/out/item-69.html".into())
    );
    assert_eq!(
        runtime.session_artifacts(s2)[MAX_ARTIFACTS_PER_SESSION - 1].target,
        DiscoveredArtifactTarget::FilePath("/home/user/out/item-6.html".into())
    );
    assert_eq!(
        runtime.total_discovered_artifact_count(),
        3 + MAX_ARTIFACTS_PER_SESSION
    );
    assert_eq!(
        runtime.all_discovered_artifacts().len(),
        3 + MAX_ARTIFACTS_PER_SESSION
    );

    runtime.session_backend_mut().push_output(
        s1,
        b"Re-emit top local HTML /home/user/repo/report.html\n".to_vec(),
    )?;
    let global_promote = runtime.pump_events_detailed_at(400)?;
    assert!(global_promote.chrome_dirty);
    assert_eq!(
        runtime.all_discovered_artifacts()[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/repo/report.html".into())
    );

    runtime.close_session(s2)?;
    assert!(runtime.session_artifacts(s2).is_empty());
    assert_eq!(runtime.total_discovered_artifact_count(), 3);
    Ok(())
}

#[test]
fn runtime_layer2_scans_only_active_dirty_focused_session_and_schedules_zero_idle_timers()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(24, 8)?;
    let s1 = runtime.spawn_local_session("narrow-active".into(), None)?;
    let s2 = runtime.spawn_local_session("narrow-background".into(), None)?;
    runtime.focus_session(s1)?;

    runtime.set_window_focused(false)?;
    runtime.session_backend_mut().push_output(
        s1,
        b"/home/user/very-long-wrapped-artifact-page.html".to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        s2,
        b"/home/user/background-wrapped-artifact-page.html".to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    assert_eq!(runtime.session_artifacts(s1).len(), 0);
    assert_eq!(runtime.session_artifacts(s2).len(), 0);
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS)?;
    assert_eq!(runtime.session_artifacts(s1).len(), 0);
    assert_eq!(runtime.session_artifacts(s2).len(), 0);

    runtime.set_window_focused(true)?;
    let outcome = runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert!(outcome.chrome_dirty);
    assert_eq!(runtime.session_artifacts(s1).len(), 1);
    assert_eq!(
        runtime.session_artifacts(s1)[0].target,
        DiscoveredArtifactTarget::FilePath(
            "/home/user/very-long-wrapped-artifact-page.html".into()
        )
    );
    assert_eq!(runtime.session_artifacts(s2).len(), 0);

    runtime.focus_session(s2)?;
    let focused_bg = runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 3)?;
    assert!(focused_bg.chrome_dirty);
    assert_eq!(runtime.session_artifacts(s2).len(), 1);
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath(
            "/home/user/background-wrapped-artifact-page.html".into()
        )
    );

    let after_debounce = 100 + TELEMETRY_POLL_INTERVAL_MS * 3 + SILENCE_DEBOUNCE_MS + 100;
    runtime.pump_events_detailed_at(after_debounce)?;
    assert_eq!(runtime.next_timer_deadline_ms(after_debounce), None);

    runtime
        .session_backend_mut()
        .push_output(s2, b"\n/home/user/no-newline-before-exit.html".to_vec())?;
    runtime.session_backend_mut().push_exit(s2, Some(0))?;
    runtime.pump_events_detailed_at(after_debounce + 100)?;
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/no-newline-before-exit.html".into())
    );
    assert_eq!(runtime.next_timer_deadline_ms(after_debounce + 100), None);
    Ok(())
}

#[test]
fn layer2_reconstructed_wrapped_path_evicts_earlier_layer1_broken_tail() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(32, 8)?;
    let s1 =
        runtime.spawn_local_session("wrapped-boundary".into(), Some("/home/user/work".into()))?;
    runtime.focus_session(s1)?;
    runtime.set_window_focused(false)?;

    runtime.session_backend_mut().push_output(
        s1,
        b"tail /owo-mux/docs/q4-audit.html\r\n/workspace/owo-mux/docs/q4-audit.html".to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    assert_eq!(runtime.session_artifacts(s1).len(), 1);
    assert_eq!(
        runtime.session_artifacts(s1)[0].target,
        DiscoveredArtifactTarget::FilePath("/owo-mux/docs/q4-audit.html".into())
    );

    runtime.set_window_focused(true)?;
    let after_layer2 = runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert!(after_layer2.chrome_dirty);
    let items = runtime.session_artifacts(s1);
    assert_eq!(
        items.len(),
        1,
        "broken Layer-1 tail should be evicted: {items:?}"
    );
    assert_eq!(
        items[0].target,
        DiscoveredArtifactTarget::FilePath("/workspace/owo-mux/docs/q4-audit.html".into())
    );

    let s2 = runtime.spawn_local_session("wrapped-mid".into(), Some("/home/user/work".into()))?;
    runtime.focus_session(s2)?;
    runtime.set_window_focused(false)?;
    runtime.session_backend_mut().push_output(
        s2,
        b"frag ux/docs/audit.html\r\n/workspace/owo-mux/docs/audit.html".to_vec(),
    )?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 3)?;
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/work/ux/docs/audit.html".into())
    );

    runtime.set_window_focused(true)?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 5)?;
    let mid_items = runtime.session_artifacts(s2);
    assert_eq!(
        mid_items.len(),
        1,
        "mid-segment broken Layer-1 tail should be evicted: {mid_items:?}"
    );
    assert_eq!(
        mid_items[0].target,
        DiscoveredArtifactTarget::FilePath("/workspace/owo-mux/docs/audit.html".into())
    );

    let s3 = runtime.spawn_local_session("keep-legit".into(), Some("/owo-mux".into()))?;
    runtime.focus_session(s3)?;
    runtime.session_backend_mut().push_output(
        s3,
        b"Local ./docs/report.html\r\n/workspace/owo-mux/docs/report.html".to_vec(),
    )?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 7)?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 9)?;
    let legit_items = runtime.session_artifacts(s3);
    assert_eq!(
        legit_items.len(),
        2,
        "legit ./docs/report.html must remain even when CWD matches suffix: {legit_items:?}"
    );

    let mut wide_runtime = build_sim_runtime(80, 8)?;
    let s4 = wide_runtime.spawn_local_session("unwrapped-pair".into(), None)?;
    wide_runtime.focus_session(s4)?;
    wide_runtime.set_window_focused(true)?;
    wide_runtime.session_backend_mut().push_output(
        s4,
        b"/tmp/report.html\r\n/Volumes/Backup/tmp/report.html\r\n".to_vec(),
    )?;
    wide_runtime.pump_events_detailed_at(100)?;
    wide_runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert_eq!(
        wide_runtime.session_artifacts(s4).len(),
        2,
        "unwrapped distinct absolute paths must not evict each other"
    );
    Ok(())
}

#[test]
fn runtime_marks_remote_host_files_as_remote_and_bounds_control_get_state_payload()
-> Result<(), Box<dyn std::error::Error>> {
    let mut sim = SimControlServer::new_with_local_session()?;
    let local_session = sim
        .runtime()
        .controller()
        .active_session_id()
        .ok_or("expected initial local session")?;
    sim.runtime_mut().register_host(Host::remote_ssh(
        HostId::new("devbox"),
        "Dev Box",
        "devbox",
    ))?;
    let remote_session = sim.runtime_mut().spawn_session(
        &HostId::new("devbox"),
        "devbox-agent".into(),
        None,
        Vec::new(),
        Some("/workspace".into()),
    )?;

    sim.runtime_mut().session_backend_mut().push_output(
        remote_session,
        b"Report: /workspace/report.html\nPR ignored: https://github.com/owo-workshop/owo-mux/pull/133\nHome: $HOME/context/artifacts/dash.html\n".to_vec(),
    )?;
    let mut many_local = String::new();
    for idx in 0..70 {
        many_local.push_str(&format!("/home/user/local/item-{idx}.html\n"));
    }
    sim.runtime_mut()
        .session_backend_mut()
        .push_output(local_session, many_local.into_bytes())?;
    sim.runtime_mut().pump_events_detailed_at(100)?;

    let discovered = sim.runtime().session_artifacts(remote_session);
    assert_eq!(discovered.len(), 2);
    assert!(discovered[0].is_remote_file);
    assert_eq!(discovered[0].host_id, HostId::new("devbox"));
    assert_eq!(
        discovered[0].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/dash.html".into())
    );
    assert!(discovered[1].is_remote_file);
    assert_eq!(discovered[1].host_id, HostId::new("devbox"));
    assert_eq!(
        discovered[1].target,
        DiscoveredArtifactTarget::FilePath("/workspace/report.html".into())
    );

    let state = sim.execute(ControlCommand::GetState)?;
    let artifact_obj = state
        .as_object()
        .and_then(|root| root.get("artifact"))
        .and_then(|val| val.as_object())
        .ok_or("missing artifact object in get_state")?;
    assert_eq!(
        artifact_obj
            .get("active_session_discovered_count")
            .and_then(|val| val.as_i64()),
        Some(2)
    );
    assert_eq!(
        artifact_obj
            .get("total_discovered_count")
            .and_then(|val| val.as_i64()),
        Some((2 + MAX_ARTIFACTS_PER_SESSION) as i64)
    );
    let serialized_discovered = artifact_obj
        .get("discovered")
        .and_then(|val| val.as_array())
        .ok_or("missing discovered array in get_state")?;
    assert_eq!(
        serialized_discovered.len(),
        MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS
    );
    Ok(())
}

#[test]
fn handles_chunk_splits_tmux_dcs_osc8_2kib_line_cap_file_url_decoding_and_clear_scopes()
-> Result<(), CoreError> {
    let mut osc_scanner = OscSignalScanner::new();
    let mut osc_events = Vec::new();
    let tmux_osc8 = b"\x1bPtmux;\x1b\x1b]8;;https://example.com/from-tmux\x1b\x1b\\\x1b\\";
    for chunk in tmux_osc8.chunks(3) {
        osc_scanner.feed(chunk, &mut osc_events);
    }
    assert_eq!(
        osc_events,
        vec![TerminalEvent::HyperlinkDiscovered(
            "https://example.com/from-tmux".into()
        )]
    );

    let mut stream_scanner = ArtifactStreamScanner::new();
    let mut candidates = Vec::new();
    let oversized_line = format!("{} /home/user/truncated.html\n", "x".repeat(3_000));
    let cr_progress_line = format!("{}\r/home/user/after-cr.html\n", "progress ".repeat(300));
    let next_line =
        "\x1b[33mfile:///home/user/My%20Report.html\x1b[0m and file:///home/user/main.rs\n";
    let combined = format!("{oversized_line}{cr_progress_line}{next_line}");
    for chunk in combined.as_bytes().chunks(7) {
        stream_scanner.feed(chunk, &mut candidates);
    }
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/after-cr.html".into())
    );
    assert_eq!(
        candidates[1].target,
        DiscoveredArtifactTarget::FilePath("/home/user/My Report.html".into())
    );

    assert!(owo_mux_core::is_renderable_artifact_path_candidate(
        "/home/user/out.html:12:4"
    ));
    assert!(owo_mux_core::is_renderable_artifact_path_candidate(
        "/home/user/diagram.svg"
    ));
    assert!(!owo_mux_core::is_renderable_artifact_path_candidate(
        "/home/user/lib.rs:12:4"
    ));
    assert!(!owo_mux_core::is_renderable_artifact_path_candidate(
        "~otheruser/out.html"
    ));
    assert!(!owo_mux_core::is_renderable_artifact_path_candidate(
        "~//etc/out.html"
    ));

    let mut runtime = build_sim_runtime(40, 10)?;
    let s1 = runtime.spawn_local_session("s1".into(), None)?;
    let s2 = runtime.spawn_local_session("s2".into(), None)?;
    runtime
        .session_backend_mut()
        .push_output(s1, b"/home/user/one.html\n".to_vec())?;
    runtime
        .session_backend_mut()
        .push_output(s2, b"/home/user/two.html\n".to_vec())?;
    runtime.pump_events_detailed_at(100)?;

    runtime
        .session_backend_mut()
        .push_output(s2, b"plain log line\n".to_vec())?;
    let second_scan = runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert!(!second_scan.chrome_dirty);
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath("/home/user/two.html".into())
    );

    assert!(runtime.clear_active_session_artifacts());
    assert_eq!(runtime.active_session_artifact_count(), 0);
    assert_eq!(runtime.total_discovered_artifact_count(), 1);

    assert!(runtime.clear_all_discovered_artifacts());
    assert_eq!(runtime.total_discovered_artifact_count(), 0);
    assert!(!runtime.clear_all_discovered_artifacts());
    Ok(())
}

#[test]
fn safe_artifact_filename_matches_artifact_sh_rules_including_truncation_and_reserved_names() {
    assert_eq!(MAX_SAFE_ARTIFACT_FILENAME_CHARS, 40);
    assert_eq!(
        safe_artifact_filename("Audit Report: Q4!"),
        "audit-report-q4"
    );
    assert_eq!(
        safe_artifact_filename("  ---Hello___World 2026---  "),
        "hello-world-2026"
    );
    assert_eq!(safe_artifact_filename(""), "artifact");
    assert_eq!(safe_artifact_filename("   !!!📄   "), "artifact");
    assert_eq!(safe_artifact_filename("latest"), "latest-artifact");
    assert_eq!(safe_artifact_filename("LATEST"), "latest-artifact");
    assert_eq!(
        safe_artifact_filename("  ---Latest!!!  "),
        "latest-artifact"
    );

    let exact_40 = "a".repeat(40);
    assert_eq!(safe_artifact_filename(&exact_40), exact_40);
    assert_eq!(safe_artifact_filename(&format!("{exact_40}z")), exact_40);

    let boundary_dash = format!("{} next", "a".repeat(39));
    assert_eq!(safe_artifact_filename(&boundary_dash), "a".repeat(39));

    let leading_punct_cut = format!("!{}b", "a".repeat(39));
    assert_eq!(safe_artifact_filename(&leading_punct_cut), "a".repeat(39));

    let mixed_unicode = "Plan — Architecture (v2.1) 🚀";
    assert_eq!(
        safe_artifact_filename(mixed_unicode),
        "plan-architecture-v2-1"
    );
}

#[test]
fn explicit_artifact_block_helper_and_distinct_titled_remote_pulls_preserve_older_chat_artifacts()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(80, 24)?;
    let session_id = runtime.spawn_local_session("devbox-agent".into(), None)?;
    runtime.focus_session(session_id)?;

    assert_eq!(runtime.latest_discovered_artifact_seq(), 0);

    runtime.session_backend_mut().push_output(
        session_id,
        concat!(
            "Plain html /home/user/plain.html\n",
            "\u{1F4C4} Artifact - Q4 Audit\n",
            "   artifact pull devbox\n",
            "\u{1F4C4} Artifact - Release Notes\n",
            "   artifact pull devbox\n",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;

    assert_eq!(runtime.latest_discovered_artifact_seq(), 3);
    let items = runtime.active_session_artifacts();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].title, "Release Notes");
    assert!(items[0].is_explicit_artifact_block());
    assert_eq!(items[1].title, "Q4 Audit");
    assert!(items[1].is_explicit_artifact_block());
    assert!(!items[2].is_explicit_artifact_block());

    runtime.session_backend_mut().push_output(
        session_id,
        "\u{1F4C4} Artifact - Q4 Audit\n   artifact pull devbox\n"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(200)?;

    let updated = runtime.active_session_artifacts();
    assert_eq!(updated.len(), 3);
    assert_eq!(updated[0].title, "Q4 Audit");
    assert_eq!(updated[1].title, "Release Notes");
    assert_eq!(runtime.latest_discovered_artifact_seq(), 4);

    runtime.session_backend_mut().push_output(
        session_id,
        "\u{1F4C4} Artifact - Q4 Audit\n   artifact pull devbox\n"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(300)?;
    assert_eq!(runtime.active_session_artifacts().len(), 3);
    assert_eq!(runtime.latest_discovered_artifact_seq(), 5);

    runtime
        .session_backend_mut()
        .push_output(session_id, b"/home/user/upgraded.html\n".to_vec())?;
    runtime.pump_events_detailed_at(400)?;
    assert_eq!(runtime.latest_discovered_artifact_seq(), 6);
    runtime.session_backend_mut().push_output(
        session_id,
        "\u{1F4C4} Artifact - Upgraded Title\n   open /home/user/upgraded.html\n"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(500)?;
    assert_eq!(runtime.latest_discovered_artifact_seq(), 7);
    assert_eq!(
        runtime.active_session_artifacts()[0].title,
        "Upgraded Title"
    );
    assert!(runtime.active_session_artifacts()[0].is_explicit_artifact_block());
    Ok(())
}

#[test]
fn layer2_viewport_scan_skips_phantom_untitled_remote_pull_when_titled_header_scrolls_off()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(40, 3)?;
    let session_id = runtime.spawn_local_session("devbox-scroll".into(), None)?;
    runtime.focus_session(session_id)?;

    runtime.session_backend_mut().push_output(
        session_id,
        "\u{1F4C4} Artifact - Scrolled Audit\r\n   artifact pull devbox\r\nline-1\r\nline-2"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;

    let items = runtime.active_session_artifacts();
    assert_eq!(items.len(), 1, "unexpected items: {items:?}");
    assert_eq!(items[0].title, "Scrolled Audit");
    assert!(items[0].is_explicit_artifact_block());
    Ok(())
}

#[test]
fn cross_deduplicates_file_path_and_remote_pull_in_either_order_preserving_title_and_path()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(80, 24)?;
    runtime.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;

    let path_first = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-path-first".into(),
        None,
        Vec::new(),
        Some("/workspace/owo-mux".into()),
    )?;
    runtime.focus_session(path_first)?;
    runtime.set_window_focused(true)?;

    runtime.session_backend_mut().push_output(
        path_first,
        concat!(
            "Saved ~/context/artifacts/owo-mux-audits.html\r\n",
            "\u{1F4C4} Artifact - owo-mux \u{2014} Audits\r\n",
            "   artifact pull devbox-hostname\r\n",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;

    let first_items = runtime.session_artifacts(path_first);
    assert_eq!(
        first_items.len(),
        1,
        "expected 1 unified artifact: {first_items:?}"
    );
    assert_eq!(first_items[0].title, "owo-mux \u{2014} Audits");
    assert_eq!(first_items[0].kind, DiscoveredArtifactKind::Html);
    assert_eq!(first_items[0].host_id, HostId::new("devbox"));
    assert!(first_items[0].is_remote_file);
    assert!(first_items[0].is_explicit_artifact_block());
    assert_eq!(
        first_items[0].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/owo-mux-audits.html".into())
    );

    let rescan = runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert!(!rescan.chrome_dirty);
    assert_eq!(runtime.session_artifacts(path_first).len(), 1);

    let pull_first = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-pull-first".into(),
        None,
        Vec::new(),
        Some("/workspace/owo-mux".into()),
    )?;
    runtime.focus_session(pull_first)?;

    runtime.session_backend_mut().push_output(
        pull_first,
        concat!(
            "\u{1F4C4} Artifact - owo-mux \u{2014} Audits\r\n",
            "   artifact pull devbox-hostname\r\n",
            "Saved ~/context/artifacts/owo-mux-audits.html\r\n",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(200)?;

    let second_items = runtime.session_artifacts(pull_first);
    assert_eq!(
        second_items.len(),
        1,
        "expected 1 unified artifact: {second_items:?}"
    );
    assert_eq!(second_items[0].title, "owo-mux \u{2014} Audits");
    assert_eq!(second_items[0].kind, DiscoveredArtifactKind::Html);
    assert_eq!(second_items[0].host_id, HostId::new("devbox"));
    assert!(second_items[0].is_remote_file);
    assert!(second_items[0].is_explicit_artifact_block());
    assert_eq!(
        second_items[0].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/owo-mux-audits.html".into())
    );

    let solo_pull = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-solo-pull".into(),
        None,
        Vec::new(),
        None,
    )?;
    runtime.focus_session(solo_pull)?;
    runtime.session_backend_mut().push_output(
        solo_pull,
        "\u{1F4C4} Artifact - Solo Remote Plan\r\n   artifact pull devbox-hostname\r\n"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(300)?;
    let solo_items = runtime.session_artifacts(solo_pull);
    assert_eq!(solo_items.len(), 1);
    assert_eq!(solo_items[0].host_id, HostId::new("devbox"));
    assert_eq!(
        solo_items[0].target,
        DiscoveredArtifactTarget::RemotePull {
            host: "devbox-hostname".into()
        }
    );

    runtime.session_backend_mut().push_output(
        solo_pull,
        b"Pointer ~/context/artifacts/latest.html\r\n".to_vec(),
    )?;
    runtime.pump_events_detailed_at(400)?;
    assert_eq!(
        runtime.session_artifacts(solo_pull).len(),
        2,
        "latest.html pointer must not merge with an unrelated titled RemotePull"
    );

    let distinct_remote = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-distinct".into(),
        None,
        Vec::new(),
        None,
    )?;
    runtime.session_backend_mut().push_output(
        distinct_remote,
        b"/tmp/a/q4-audit.html\r\n/tmp/b/q4-audit.html\r\n".to_vec(),
    )?;
    runtime.pump_events_detailed_at(500)?;
    assert_eq!(
        runtime.session_artifacts(distinct_remote).len(),
        2,
        "distinct remote FilePaths with matching stems must stay separate"
    );

    let seq_check = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-seq-check".into(),
        None,
        Vec::new(),
        None,
    )?;
    runtime.session_backend_mut().push_output(
        seq_check,
        "\u{1F4C4} Artifact - Auto Open Once\r\n   artifact pull devbox\r\n"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(600)?;
    let seq_after_pull = runtime.session_artifacts(seq_check)[0].last_seen_seq;
    runtime.session_backend_mut().push_output(
        seq_check,
        b"Saved ~/context/artifacts/auto-open-once.html\r\n".to_vec(),
    )?;
    let upgrade_outcome = runtime.pump_events_detailed_at(700)?;
    assert!(upgrade_outcome.chrome_dirty);
    let seq_items = runtime.session_artifacts(seq_check);
    assert_eq!(seq_items.len(), 1);
    assert_eq!(
        seq_items[0].last_seen_seq, seq_after_pull,
        "plain Text FilePath upgrading an ArtifactBlock RemotePull must not bump last_seen_seq"
    );

    Ok(())
}

#[test]
fn local_session_keeps_local_file_path_and_remote_pull_separate_in_both_orders()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(80, 24)?;
    let local_path_first = runtime.spawn_local_session("local-path-first".into(), None)?;
    runtime.session_backend_mut().push_output(
        local_path_first,
        concat!(
            "Local /home/user/q4-audit.html\r\n",
            "\u{1F4C4} Artifact - Q4 Audit\r\n",
            "   artifact pull devbox\r\n",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    let path_first_items = runtime.session_artifacts(local_path_first);
    assert_eq!(
        path_first_items.len(),
        2,
        "local FilePath and remote RemotePull must stay separate: {path_first_items:?}"
    );
    assert!(path_first_items[0].is_remote_file);
    assert_eq!(path_first_items[0].host_id, HostId::new("devbox"));
    assert!(!path_first_items[1].is_remote_file);
    assert_eq!(path_first_items[1].host_id, HostId::new("local"));

    let local_pull_first = runtime.spawn_local_session("local-pull-first".into(), None)?;
    runtime.session_backend_mut().push_output(
        local_pull_first,
        concat!(
            "\u{1F4C4} Artifact - Q4 Audit\r\n",
            "   artifact pull devbox\r\n",
            "Local /home/user/q4-audit.html\r\n",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(200)?;
    let pull_first_items = runtime.session_artifacts(local_pull_first);
    assert_eq!(
        pull_first_items.len(),
        2,
        "remote RemotePull must not be clobbered by a local FilePath: {pull_first_items:?}"
    );
    assert!(!pull_first_items[0].is_remote_file);
    assert!(pull_first_items[1].is_remote_file);
    assert_eq!(pull_first_items[1].host_id, HostId::new("devbox"));
    Ok(())
}

#[test]
fn layer2_wrapped_line_repairs_cross_deduped_artifact_block_tail_without_duplicates()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(32, 8)?;
    runtime.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;
    let remote = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-wrapped".into(),
        None,
        Vec::new(),
        Some("/workspace/projects".into()),
    )?;
    runtime.focus_session(remote)?;
    runtime.set_window_focused(false)?;

    runtime.session_backend_mut().push_output(
        remote,
        concat!(
            "\u{1F4C4} Artifact - Q4 Audit\r\n",
            "   artifact pull devbox-hostname\r\n",
            "tail /owo-mux/docs/q4-audit.html\r\n",
            "/workspace/projects/owo-mux/docs/q4-audit.html",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    assert_eq!(runtime.session_artifacts(remote).len(), 1);
    assert_eq!(
        runtime.session_artifacts(remote)[0].target,
        DiscoveredArtifactTarget::FilePath("/owo-mux/docs/q4-audit.html".into())
    );

    runtime.set_window_focused(true)?;
    let repaired = runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert!(repaired.chrome_dirty);
    let items = runtime.session_artifacts(remote);
    assert_eq!(
        items.len(),
        1,
        "Layer-2 wrapped reconstruction must upgrade broken ArtifactBlock tail in-place: {items:?}"
    );
    assert_eq!(items[0].title, "Q4 Audit");
    assert!(items[0].is_explicit_artifact_block());
    assert_eq!(
        items[0].target,
        DiscoveredArtifactTarget::FilePath("/workspace/projects/owo-mux/docs/q4-audit.html".into())
    );
    Ok(())
}

#[test]
fn layer2_local_artifact_block_does_not_suppress_remote_pull_while_same_host_remote_block_does()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(40, 4)?;
    runtime.register_host(Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox"))?;

    let remote = runtime.spawn_session(
        &HostId::new("devbox"),
        "devbox-scrolled".into(),
        None,
        Vec::new(),
        None,
    )?;
    runtime.focus_session(remote)?;
    runtime.set_window_focused(true)?;
    runtime.session_backend_mut().push_output(
        remote,
        concat!(
            "Saved ~/context/artifacts/scrolled-audit.html\r\n",
            "\u{1F4C4} Artifact - Scrolled Audit\r\n",
            "   artifact pull devbox-hostname\r\n",
            "line-1\r\nline-2\r\nline-3",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    let remote_items = runtime.session_artifacts(remote);
    assert_eq!(remote_items.len(), 1, "unexpected items: {remote_items:?}");
    assert_eq!(remote_items[0].title, "Scrolled Audit");

    let local = runtime.spawn_local_session("local-mixed".into(), None)?;
    runtime.focus_session(local)?;
    runtime.set_window_focused(false)?;
    runtime.session_backend_mut().push_output(
        local,
        concat!(
            "\u{1F4C4} Artifact - Local Notes\r\n",
            "   open /home/user/local-notes.html\r\n",
            "artifact pull devbox",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(200)?;
    assert_eq!(runtime.session_artifacts(local).len(), 1);

    runtime.set_window_focused(true)?;
    runtime.pump_events_detailed_at(200 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    let local_items = runtime.session_artifacts(local);
    assert_eq!(
        local_items.len(),
        2,
        "local ArtifactBlock must not suppress Layer-2 untitled RemotePull: {local_items:?}"
    );
    Ok(())
}

#[test]
fn stream_scanner_neon_fast_paths_preserve_exact_parity_across_chunk_splits_and_csi_boundaries() {
    let long_sgr = format!("\x1b[{}m", "38;2;122;184;255;".repeat(4));
    let stream = format!(
        concat!(
            "\x1b[1;38;2;122;184;255m   Compiling\x1b[0m owo-mux-core v0.1.0 (/workspace/repo/crates/owo-mux-core)\r\n",
            "spinner 10%\rspinner 50%\rSaved /workspace/repo/reports/progress.html\r\n",
            "{long_sgr}\u{1F4C4} Artifact - Cross Boundary Plan\x1b[0m\r\n",
            "   open /workspace/repo/artifacts/cross-boundary.HTM\r\n",
            "0123456789abcdef\x1b[0m/workspace/repo/out/at-16b.html\n",
            "{pad60}/workspace/repo/out/at-64b.html\r\n",
            "\x1b[38;2;255;128;64martifact pull devbox-edge\x1b[0m\r\n",
            "\x1b]8;;https://example.com\x07ignored link\x1b]8;;\x07\r\n",
            "trailing line without newline /workspace/repo/out/final.html"
        ),
        long_sgr = long_sgr,
        pad60 = "x".repeat(60),
    );

    let mut full_scanner = ArtifactStreamScanner::new();
    let mut expected = Vec::new();
    full_scanner.feed(stream.as_bytes(), &mut expected);
    full_scanner.flush_pending(&mut expected);

    assert_eq!(expected.len(), 6, "expected 6 candidates: {expected:?}");

    for chunk_size in [1, 2, 3, 7, 15, 16, 17, 31, 63, 64, 65, 128] {
        let mut scanner = ArtifactStreamScanner::new();
        let mut actual = Vec::new();
        for chunk in stream.as_bytes().chunks(chunk_size) {
            scanner.feed(chunk, &mut actual);
        }
        scanner.flush_pending(&mut actual);
        assert_eq!(
            actual, expected,
            "chunk_size={chunk_size} diverged from full-buffer scan"
        );
    }

    let non_artifact_lines = [
        b"   Compiling owo-mux-core v0.1.0 (/workspace/repo/crates/owo-mux-core)".as_slice(),
        b"test palette::fuzzy_match_prefers_basename_matches ... ok".as_slice(),
        b"warning[clippy::perf]: crates/owo-mux-app/src/terminal_canvas.rs:214:17".as_slice(),
        b"    Finished `release` profile [optimized] target(s) in 4.18s".as_slice(),
        b"git status --short --branch main...origin/main".as_slice(),
        b"Checking memory alignment across 16B and 64B NEON lanes".as_slice(),
    ];
    for line in non_artifact_lines {
        assert!(
            !line_may_contain_artifact(line),
            "unexpected pre-filter hit on {:?}",
            String::from_utf8_lossy(line)
        );
    }
}

#[test]
fn degenerate_dot_only_and_blank_artifact_titles_fall_back_to_filename_or_are_rejected()
-> Result<(), CoreError> {
    assert!(is_degenerate_artifact_title(""));
    assert!(is_degenerate_artifact_title("   \t  "));
    assert!(is_degenerate_artifact_title("."));
    assert!(is_degenerate_artifact_title("..."));
    assert!(is_degenerate_artifact_title("......"));
    assert!(is_degenerate_artifact_title("\u{2026}"));
    assert!(is_degenerate_artifact_title("\u{2026}\u{2026}"));
    assert!(is_degenerate_artifact_title("\u{00B7}"));
    assert!(is_degenerate_artifact_title("... \u{00B7} \u{2026}"));

    assert!(!is_degenerate_artifact_title("report"));
    assert!(!is_degenerate_artifact_title("v1.2"));
    assert!(!is_degenerate_artifact_title("....html"));

    let mut runtime = build_sim_runtime(100, 24)?;
    let session = runtime.spawn_local_session("degenerate-test".into(), None)?;
    runtime.focus_session(session)?;
    runtime.session_backend_mut().push_output(
        session,
        concat!(
            "\u{1F4C4} Artifact - ...\r\n",
            "   open /workspace/reports/clean-audit.html\r\n",
            "\u{1F4C4} Artifact - \u{2026}\r\n",
            "   open /workspace/reports/second-report.html\r\n",
            "Saved /workspace/reports/..html\r\n",
            "Ignored /workspace/reports/....html\r\n",
        )
        .as_bytes()
        .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;

    let items = runtime.session_artifacts(session);
    assert_eq!(items.len(), 3, "unexpected discovered artifacts: {items:?}");
    let titles: Vec<&str> = items.iter().map(|item| item.title.as_str()).collect();
    assert!(
        titles.contains(&"clean-audit"),
        "dot-only explicit title must fall back to filename stem: {titles:?}"
    );
    assert!(
        titles.contains(&"second-report"),
        "ellipsis-only explicit title must fall back to filename stem: {titles:?}"
    );
    assert!(
        titles.contains(&"..html"),
        "dot-only file stem must fall back to full filename: {titles:?}"
    );
    for item in items {
        assert!(
            !is_degenerate_artifact_title(&item.title),
            "recorded artifact had degenerate title: {item:?}"
        );
    }
    Ok(())
}

#[test]
fn remove_prune_restore_re_emit_and_missing_archive_bounds_and_cleanup() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(80, 24)?;
    let s1 = runtime.spawn_local_session("agent-1".into(), Some("/home/user/repo".into()))?;
    let s2 = runtime.spawn_local_session("agent-2".into(), None)?;
    runtime.focus_session(s1)?;
    runtime.set_window_focused(true)?;

    runtime.session_backend_mut().push_output(
        s1,
        b"One /home/user/repo/first.html\nTwo /home/user/repo/second.html\nThree /home/user/repo/third.html\n".to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;

    assert_eq!(runtime.session_artifacts(s1).len(), 3);
    let second_key = runtime.session_artifacts(s1)[1].dedup_key.clone();
    let removed = runtime
        .remove_session_artifact(s1, &second_key)
        .ok_or_else(|| CoreError::backend("test", "expected second artifact to be removed"))?;
    assert_eq!(removed.dedup_key, second_key);
    assert_eq!(runtime.session_artifacts(s1).len(), 2);
    assert!(runtime.remove_session_artifact(s1, &second_key).is_none());

    assert!(runtime.restore_session_artifact(removed.clone()));
    assert!(!runtime.restore_session_artifact(removed.clone()));
    let restored_titles: Vec<&str> = runtime
        .session_artifacts(s1)
        .iter()
        .map(|item| item.title.as_str())
        .collect();
    assert_eq!(restored_titles, vec!["third", "second", "first"]);

    let pruned = runtime
        .prune_missing_session_artifact(s1, &second_key)
        .ok_or_else(|| CoreError::backend("test", "expected second artifact to be pruned"))?;
    assert_eq!(pruned.dedup_key, second_key);
    assert_eq!(runtime.session_artifacts(s1).len(), 2);
    assert_eq!(runtime.missing_session_artifacts(s1).len(), 1);
    assert_eq!(
        runtime.missing_session_artifacts(s1)[0].dedup_key,
        second_key
    );

    runtime.session_backend_mut().push_output(
        s1,
        b"plain log line while second.html stays on screen\n".to_vec(),
    )?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert_eq!(
        runtime.session_artifacts(s1).len(),
        2,
        "Layer 2 viewport scan must not resurrect a pruned missing artifact"
    );

    runtime
        .session_backend_mut()
        .push_output(s1, b"Re-emitted /home/user/repo/second.html\n".to_vec())?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 3)?;
    assert_eq!(runtime.session_artifacts(s1).len(), 3);
    assert_eq!(runtime.session_artifacts(s1)[0].title, "second");
    assert!(
        runtime.missing_session_artifacts(s1).is_empty(),
        "re-emitting a missing artifact must clear it from missing_archive"
    );

    let third_key = runtime.session_artifacts(s1)[1].dedup_key.clone();
    assert!(
        runtime
            .prune_missing_session_artifact(s1, &third_key)
            .is_some()
    );
    assert_eq!(runtime.missing_session_artifacts(s1).len(), 1);
    assert!(runtime.clear_session_artifacts(s1));
    assert!(runtime.session_artifacts(s1).is_empty());
    assert!(runtime.missing_session_artifacts(s1).is_empty());

    let mut overflow_keys = Vec::new();
    for idx in 0..(MAX_ARTIFACTS_PER_SESSION + 6) {
        let line = format!("/home/user/overflow/item-{idx}.html\n");
        runtime
            .session_backend_mut()
            .push_output(s2, line.into_bytes())?;
        runtime.pump_events_detailed_at(500 + (idx as u64) * 10)?;
        let key = runtime.session_artifacts(s2)[0].dedup_key.clone();
        overflow_keys.push(key.clone());
        assert!(runtime.prune_missing_session_artifact(s2, &key).is_some());
    }
    assert_eq!(
        runtime.missing_session_artifacts(s2).len(),
        MAX_ARTIFACTS_PER_SESSION
    );
    assert_eq!(
        runtime.missing_session_artifacts(s2)[0].dedup_key,
        overflow_keys[MAX_ARTIFACTS_PER_SESSION + 5]
    );

    let archived_before_close = runtime.missing_session_artifacts(s2)[0].clone();
    runtime.close_session(s2)?;
    assert!(runtime.missing_session_artifacts(s2).is_empty());
    assert!(
        !runtime.restore_session_artifact(archived_before_close),
        "closed session must not accept restored artifacts"
    );
    Ok(())
}

/// Scrubbed `mcp__claude-artifacts__publish_version` tool result as Claude Code renders it (`#372`).
const CLAUDE_PUBLISH_RESULT_LINE: &str = "  \u{23BF}  {\"contract\":\"0.0.0\",\"favicon\":\"\",\"folder_audience\":\"owner\",\"history\":[\"0000000000-0000\"],\"icon\":\"Chart\",\"read\":\"owner\",\"seq\":1,\"slug\":\"00000000-0000-4000-8000-000000000001\",\"title\":\"Status Page\",\"url\":\"https://claude.ai/artifact/AaaaBbbbCccc1111Dddd22\",\"version\":\"0000000000-0000\"}\n";
/// Scrubbed agent reply echoing the published claude.ai artifact URL (`#372`).
const CLAUDE_REPLY_LINE: &str = "\u{23FA} I made a status page, private to you: https://claude.ai/artifact/DdddEeeeFfff2222Gggg33\n";
/// Scrubbed harness `artifact.sh open "<title>" <url>` output for a claude.ai artifact (`#372`).
const ARTIFACT_SH_URL_BLOCK: &str =
    "\u{1F4C4} Artifact - Parked Items\n   https://claude.ai/artifact/DdddEeeeFfff2222Gggg33\n";

#[test]
fn stream_scanner_discovers_claude_ai_artifact_urls_from_publish_result_reply_and_artifact_sh() {
    assert!(line_may_contain_artifact(CLAUDE_REPLY_LINE.as_bytes()));

    let mut scanner = ArtifactStreamScanner::new();
    let mut found: Vec<RawArtifactCandidate> = Vec::new();
    let stream = format!(
        "{CLAUDE_PUBLISH_RESULT_LINE}{CLAUDE_REPLY_LINE}{ARTIFACT_SH_URL_BLOCK}\
         \x1b]8;;https://claude.ai/artifact/GgggHhhh3333JjjjKkkk44\x1b\\https://claude.ai/artifact/GgggHhhh3333JjjjKkkk44\x1b]8;;\x1b\\\n\
         Not artifacts: https://claude.ai/new https://claude.ai/artifact/ https://claude.ai/artifact/AaaaBbbbCccc https://example.com/artifact/AaaaBbbbCccc1111Dddd22\n"
    );
    scanner.feed(stream.as_bytes(), &mut found);

    let targets: Vec<(
        DiscoveredArtifactKind,
        DiscoveredArtifactSource,
        Option<&str>,
        DiscoveredArtifactTarget,
    )> = found
        .iter()
        .map(|item| {
            (
                item.kind,
                item.source,
                item.title.as_deref(),
                item.target.clone(),
            )
        })
        .collect();
    assert_eq!(
        targets,
        vec![
            (
                DiscoveredArtifactKind::Url,
                DiscoveredArtifactSource::Text,
                None,
                DiscoveredArtifactTarget::Url(
                    "https://claude.ai/artifact/AaaaBbbbCccc1111Dddd22".into()
                )
            ),
            (
                DiscoveredArtifactKind::Url,
                DiscoveredArtifactSource::Text,
                None,
                DiscoveredArtifactTarget::Url(
                    "https://claude.ai/artifact/DdddEeeeFfff2222Gggg33".into()
                )
            ),
            (
                DiscoveredArtifactKind::Url,
                DiscoveredArtifactSource::ArtifactBlock,
                Some("Parked Items"),
                DiscoveredArtifactTarget::Url(
                    "https://claude.ai/artifact/DdddEeeeFfff2222Gggg33".into()
                )
            ),
            (
                DiscoveredArtifactKind::Url,
                DiscoveredArtifactSource::Text,
                None,
                DiscoveredArtifactTarget::Url(
                    "https://claude.ai/artifact/GgggHhhh3333JjjjKkkk44".into()
                )
            ),
        ]
    );
}

#[test]
fn runtime_lists_each_claude_ai_artifact_once_newest_first_with_block_title()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(80, 24)?;
    let s1 = runtime.spawn_local_session("agent-1".into(), Some("/home/user/repo".into()))?;
    let s2 = runtime.spawn_local_session("agent-2".into(), None)?;
    runtime.focus_session(s1)?;

    runtime.session_backend_mut().push_output(
        s1,
        format!("{CLAUDE_PUBLISH_RESULT_LINE}Local /home/user/repo/report.html\n").into_bytes(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    runtime.session_backend_mut().push_output(
        s1,
        format!(
            "{CLAUDE_REPLY_LINE}{ARTIFACT_SH_URL_BLOCK}\x1b]8;;https://claude.ai/artifact/AaaaBbbbCccc1111Dddd22\x1b\\Status Page\x1b]8;;\x1b\\\n"
        )
        .into_bytes(),
    )?;
    runtime.pump_events_detailed_at(200)?;

    let items = runtime.session_artifacts(s1);
    let rows: Vec<(&str, DiscoveredArtifactKind, String)> = items
        .iter()
        .map(|item| (item.title.as_str(), item.kind, item.target.display_target()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                "claude.ai/artifact/AaaaBbbbCccc1111Dddd22",
                DiscoveredArtifactKind::Url,
                "https://claude.ai/artifact/AaaaBbbbCccc1111Dddd22".to_string()
            ),
            (
                "Parked Items",
                DiscoveredArtifactKind::Url,
                "https://claude.ai/artifact/DdddEeeeFfff2222Gggg33".to_string()
            ),
            (
                "report",
                DiscoveredArtifactKind::Html,
                "/home/user/repo/report.html".to_string()
            ),
        ]
    );
    assert!(runtime.session_artifacts(s2).is_empty());
    assert_eq!(runtime.all_discovered_artifacts().len(), 3);
    Ok(())
}

#[test]
fn auto_discovers_antigravity_brain_markdown_artifacts_and_ignores_generic_markdown()
-> Result<(), CoreError> {
    let mut scanner = ArtifactStreamScanner::new();
    let mut found = Vec::new();

    scanner.feed(
        concat!(
            "Done researching the unified config design.\n",
            "Saved the research report to ~/.gemini/antigravity-cli/brain/4e6a6349-48c0-47fc-9fd8-29820a42ef40/unified-state-config-research.md.\n",
            "Let me know if you want me to proceed.\n",
        )
        .as_bytes(),
        &mut found,
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, DiscoveredArtifactKind::Markdown);
    assert_eq!(found[0].kind.badge_label(), "MD");
    assert_eq!(found[0].kind.wire_name(), "markdown");
    assert_eq!(
        found[0].target,
        DiscoveredArtifactTarget::FilePath(
            "~/.gemini/antigravity-cli/brain/4e6a6349-48c0-47fc-9fd8-29820a42ef40/unified-state-config-research.md"
                .into()
        )
    );

    found.clear();
    scanner.feed(
        concat!(
            "Updated README.md and /repo/docs/notes.md.\n",
            "Traversal ~/.gemini/antigravity-cli/brain/../../README.md should be ignored.\n",
            "Plan: /Users/example/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/plan.md\n",
            "Walkthrough: $HOME/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/walkthrough.md\n",
            "File URL: file:///Users/example/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/report.md\n",
        )
        .as_bytes(),
        &mut found,
    );
    let rows: Vec<(DiscoveredArtifactKind, DiscoveredArtifactSource, String)> = found
        .iter()
        .map(|candidate| {
            (
                candidate.kind,
                candidate.source,
                candidate.target.display_target(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                DiscoveredArtifactKind::Markdown,
                DiscoveredArtifactSource::Text,
                "/Users/example/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/plan.md"
                    .to_string(),
            ),
            (
                DiscoveredArtifactKind::Markdown,
                DiscoveredArtifactSource::Text,
                "~/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/walkthrough.md"
                    .to_string(),
            ),
            (
                DiscoveredArtifactKind::Markdown,
                DiscoveredArtifactSource::Text,
                "/Users/example/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/report.md"
                    .to_string(),
            ),
        ]
    );

    let mut runtime = build_sim_runtime(80, 24)?;
    let s1 = runtime.spawn_local_session("agent-md".into(), None)?;
    runtime.focus_session(s1)?;
    runtime.session_backend_mut().push_output(
        s1,
        b"Link: \x1b]8;;file:///Users/example/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/osc8-notes.md\x1b\\notes\x1b]8;;\x1b\\\n"
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    let items = runtime.session_artifacts(s1);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, DiscoveredArtifactKind::Markdown);
    assert_eq!(items[0].source, DiscoveredArtifactSource::Osc8);
    assert_eq!(
        items[0].target,
        DiscoveredArtifactTarget::FilePath(
            "/Users/example/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/osc8-notes.md"
                .into()
        )
    );

    assert!(!owo_mux_core::line_may_contain_artifact(
        b"README.md updated cleanly"
    ));
    assert!(!owo_mux_core::line_may_contain_artifact(
        b"See /repo/docs/notes.md for details"
    ));
    assert!(owo_mux_core::line_may_contain_artifact(
        b"Wrote ~/.gemini/antigravity-cli/brain/uuid/plan.md."
    ));
    Ok(())
}

#[test]
fn scan_all_session_artifact_viewports_discovers_wrapped_paths_in_background_sessions()
-> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(40, 8)?;
    let background = runtime.spawn_local_session("bg-session".into(), None)?;
    let foreground = runtime.spawn_local_session("fg-session".into(), None)?;
    runtime.focus_session(foreground)?;
    runtime.set_window_focused(true)?;

    runtime.session_backend_mut().push_output(
        background,
        b"Saved ~/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/plan-report.md"
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;

    let before = runtime.session_artifacts(background);
    assert!(
        !before.iter().any(|item| {
            item.target
                == DiscoveredArtifactTarget::FilePath(
                    "~/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/plan-report.md"
                        .into(),
                )
        }),
        "periodic active-only viewport scan should not have scanned background session: {before:?}"
    );

    let updated = runtime.scan_all_session_artifact_viewports()?;
    assert!(updated);
    let after = runtime.session_artifacts(background);
    assert!(
        after.iter().any(|item| {
            item.kind == DiscoveredArtifactKind::Markdown
                && item.target
                    == DiscoveredArtifactTarget::FilePath(
                        "~/.gemini/antigravity-cli/brain/11111111-2222-3333-4444-555555555555/plan-report.md"
                            .into(),
                    )
        }),
        "scan_all_session_artifact_viewports must reconstruct wrapped background paths: {after:?}"
    );
    Ok(())
}

#[test]
fn index_local_artifact_store_prefers_owo_artifacts_falls_back_to_context_and_deduplicates()
-> Result<(), Box<dyn std::error::Error>> {
    let unique = format!(
        "owo-mux-test-local-store-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    let fake_home = std::env::temp_dir().join(unique);
    let owo_dir = fake_home.join(".owo/artifacts");
    let legacy_dir = fake_home.join("context/artifacts");
    std::fs::create_dir_all(&owo_dir)?;
    std::fs::create_dir_all(&legacy_dir)?;

    let owo_report = owo_dir.join("fresh-report.html");
    let owo_latest = owo_dir.join("latest.html");
    let owo_ignored = owo_dir.join("notes.txt");
    let legacy_report = legacy_dir.join("legacy-audit.html");
    std::fs::write(&owo_report, b"<html>Fresh</html>")?;
    std::fs::write(&owo_latest, b"<html>Latest</html>")?;
    std::fs::write(&owo_ignored, b"plain text")?;
    std::fs::write(&legacy_report, b"<html>Legacy</html>")?;

    let mut runtime = build_sim_runtime(80, 24)?;
    runtime.register_host(Host::remote_ssh(
        HostId::new("devbox"),
        "Dev Box",
        "devbox",
    ))?;
    let local = runtime.spawn_local_session("local-main".into(), None)?;
    let remote = runtime.spawn_session(
        &HostId::new("devbox"),
        "remote-main".into(),
        None,
        Vec::new(),
        None,
    )?;
    runtime.focus_session(remote)?;

    assert!(runtime.index_local_artifact_store_in(&fake_home));
    assert!(
        runtime.session_artifacts(remote).is_empty(),
        "local store artifacts must never be attributed to a remote session"
    );
    let local_items = runtime.session_artifacts(local);
    assert_eq!(local_items.len(), 1, "unexpected local items: {local_items:?}");
    assert_eq!(
        local_items[0].target,
        DiscoveredArtifactTarget::FilePath(owo_report.to_string_lossy().into_owned())
    );
    assert!(!local_items[0].is_remote_file);

    // Repeating index is idempotent and does not duplicate across local sessions.
    let local_two = runtime.spawn_local_session("local-second".into(), None)?;
    runtime.focus_session(local_two)?;
    assert!(!runtime.index_local_artifact_store_in(&fake_home));
    assert!(runtime.session_artifacts(local_two).is_empty());

    // Removing ~/.owo/artifacts triggers fallback to ~/context/artifacts.
    std::fs::remove_dir_all(&owo_dir)?;
    assert!(runtime.index_local_artifact_store_in(&fake_home));
    let fallback_items = runtime.session_artifacts(local_two);
    assert_eq!(fallback_items.len(), 1);
    assert_eq!(
        fallback_items[0].target,
        DiscoveredArtifactTarget::FilePath(legacy_report.to_string_lossy().into_owned())
    );

    let _ = std::fs::remove_dir_all(&fake_home);
    Ok(())
}
