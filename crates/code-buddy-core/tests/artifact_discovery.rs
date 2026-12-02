#![cfg(feature = "sim")]

use code_buddy_core::{
    ArtifactStreamScanner, CockpitRuntime, ControlCommand, ControlServer, CoreError,
    DiscoveredArtifactKind, DiscoveredArtifactSource, DiscoveredArtifactTarget, Host, HostId,
    MAX_ARTIFACTS_PER_SESSION, MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS, MAX_OSC8_HYPERLINK_BYTES,
    MAX_SAFE_ARTIFACT_FILENAME_CHARS, OscSignalScanner, RawArtifactCandidate, SILENCE_DEBOUNCE_MS,
    SimControlServer, SimSessionBackend, SimTerminalBackend, TELEMETRY_POLL_INTERVAL_MS,
    TerminalEvent, TerminalSize, line_may_contain_artifact, resolve_relative_artifact_path,
    safe_artifact_filename,
};

type SimRuntime = CockpitRuntime<SimSessionBackend, SimTerminalBackend>;

fn build_sim_terminal(size: TerminalSize) -> Result<SimTerminalBackend, CoreError> {
    Ok(SimTerminalBackend::new(size))
}

fn build_sim_runtime(cols: u16, rows: u16) -> Result<SimRuntime, CoreError> {
    let size = TerminalSize::new(cols, rows, 8, 16)?;
    Ok(CockpitRuntime::new(
        Host::local(HostId::new("mbp"), "MacBook Pro"),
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
          \x1b]8;;file:///Users/dev/report.html\x07Report\x1b]8;;\x07\
          \x1b]8;;javascript:alert(1)\x1b\\Bad\x1b]8;;\x1b\\",
        &mut events,
    );

    assert_eq!(
        events,
        vec![
            TerminalEvent::HyperlinkDiscovered("https://example.com/docs".into()),
            TerminalEvent::HyperlinkDiscovered("file:///Users/dev/report.html".into()),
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
        b"compiling crates/code-buddy-core/src/lib.rs in 1.2s"
    ));
    assert!(!line_may_contain_artifact(b"README.md updated cleanly"));
    assert!(!line_may_contain_artifact(
        b"https://github.com/constdecimalserrno/code-buddy/pull/133"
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
    assert!(line_may_contain_artifact(b"   artifact pull mini"));
    assert!(line_may_contain_artifact(b"Saved ./out/report.html"));
    assert!(line_may_contain_artifact(b"Saved /Users/dev/page.HTM"));
    assert!(line_may_contain_artifact(b"file:///Users/dev/report.html"));

    let mut scanner = ArtifactStreamScanner::new();
    let mut found: Vec<RawArtifactCandidate> = Vec::new();
    let stream = concat!(
        "\x1b[32m\u{1F4C4} Artifact - Q4 Audit\x1b[0m\r\n",
        "   open ~/context/artifacts/q4-audit.html\r\n",
        "\u{1F4C4} Artifact - Remote Plan\n",
        "   `artifact pull mini`\n",
        "\u{1F4C4} Artifact - Backtick Block\n",
        "   `open ~/context/artifacts/backtick.html`\n",
        "\u{1F4C4} Artifact - Quoted File URL\n",
        "   open \"file:///Users/dev/My%20Quoted.html\"\n",
        "\u{1F4C4} Artifact - Safari Block\n",
        "   open -a Safari /Users/dev/safari.html\n",
        "\u{1F4C4} Artifact - PR Link\n",
        "   https://github.com/constdecimalserrno/code-buddy/pull/133\n",
        "\u{1F4C4} Artifact - SVG Block\n",
        "   open ./charts/flow.svg\n",
        "- Artifact - Not an artifact block\n",
        "PR opened: https://github.com/constdecimalserrno/code-buddy/pull/133\n",
        "Remote HTML URL ignored: https://example.com/docs/report.html\n",
        "Dev server ready at \x1b[1;36mlocalhost:3000/dashboard\x1b[0m and localhost:3000/index.html and 127.0.0.1:8080/report.html and mini:~/context/artifacts/remote.html.\n",
        "Ignore placeholders: https://... artifact pull <host> ~/.../a.html\n",
        "Ignore code and non-HTML files: src/main.rs /tmp/preview.png [Flow](./charts/flow.svg) ../spec.PDF /tmp/a.jpg /tmp/b.gif /tmp/c.webp file:///Users/dev/diagram.svg\n",
        "diff --git a/docs/report.html b/docs/report.html\n",
        "--- \"a/docs/sub dir/report.html\"\n",
        "+++ b/docs/report.html\n",
        "Wrapped root tails ignored: /report.html /index.HTM\n",
        "Home env paths: $HOME/context/artifacts/home-report.html ${HOME}/context/artifacts/braced.htm \"$HOME\"/context/artifacts/quoted-home.html\n",
        "Quoted with spaces: \"/Users/dev/My Reports/q4 audit.html\" and '/Volumes/Tabletop/Office/My Plan.HTM' and (\"/Users/dev/My Reports/paren audit.html\") and out=\"/Users/dev/My Reports/kv audit.html\",\n",
        "\x1b[1;1H/Users/dev/csi-row.html\x1b[2;1HReady\x1b[1C/Users/dev/csi-col.htm\n",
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
            host: "mini".into()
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
        DiscoveredArtifactTarget::FilePath("/Users/dev/My Quoted.html".into())
    );

    assert_eq!(found[4].source, DiscoveredArtifactSource::ArtifactBlock);
    assert_eq!(found[4].title.as_deref(), Some("Safari Block"));
    assert_eq!(
        found[4].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/safari.html".into())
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
        DiscoveredArtifactTarget::FilePath("/Users/dev/My Reports/q4 audit.html".into())
    );

    assert_eq!(found[9].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[9].target,
        DiscoveredArtifactTarget::FilePath("/Volumes/Tabletop/Office/My Plan.HTM".into())
    );

    assert_eq!(found[10].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[10].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/My Reports/paren audit.html".into())
    );

    assert_eq!(found[11].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[11].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/My Reports/kv audit.html".into())
    );

    assert_eq!(found[12].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[12].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/csi-row.html".into())
    );

    assert_eq!(found[13].kind, DiscoveredArtifactKind::Html);
    assert_eq!(
        found[13].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/csi-col.htm".into())
    );
}

#[test]
fn resolves_relative_artifact_paths_and_normalizes_home_env_vars_before_joining_cwd() {
    assert_eq!(
        resolve_relative_artifact_path("./out/report.html", Some("/Users/dev/repo")),
        "/Users/dev/repo/out/report.html"
    );
    assert_eq!(
        resolve_relative_artifact_path("../shared/diagram.svg", Some("/Users/dev/repo/sub")),
        "/Users/dev/repo/shared/diagram.svg"
    );
    assert_eq!(
        resolve_relative_artifact_path("~/context/artifacts/a.html", Some("/Users/dev/repo")),
        "~/context/artifacts/a.html"
    );
    assert_eq!(
        resolve_relative_artifact_path("$HOME/context/artifacts/a.html", Some("/Users/dev/repo")),
        "~/context/artifacts/a.html"
    );
    assert_eq!(
        resolve_relative_artifact_path(
            "${HOME}/context/artifacts/b.htm",
            Some("/Volumes/Tabletop/Office/code-buddy")
        ),
        "~/context/artifacts/b.htm"
    );
    assert_eq!(
        resolve_relative_artifact_path("/tmp/direct.pdf", Some("/Users/dev/repo")),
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
    let s1 = runtime.spawn_local_session("agent-1".into(), Some("/Users/dev/repo".into()))?;
    let s2 = runtime.spawn_local_session("agent-2".into(), None)?;
    runtime.focus_session(s1)?;

    runtime.session_backend_mut().push_output(
        s1,
        b"First /Users/dev/repo/report.html\nSecond /Users/dev/repo/other.html\n\x1b]8;;https://github.com/constdecimalserrno/code-buddy/pull/133\x1b\\PR #133\x1b]8;;\x1b\\\n\x1b]8;;file:///Users/dev/repo/osc8-page.html\x1b\\Page\x1b]8;;\x1b\\\n".to_vec(),
    )?;
    let outcome = runtime.pump_events_detailed_at(100)?;
    assert!(outcome.chrome_dirty);
    assert_eq!(runtime.active_session_artifact_count(), 3);
    assert_eq!(
        runtime.active_session_artifacts()[0].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/repo/osc8-page.html".into())
    );
    assert_eq!(runtime.active_session_artifacts()[0].title, "osc8-page");
    assert_eq!(
        runtime.active_session_artifacts()[1].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/repo/other.html".into())
    );
    assert_eq!(runtime.active_session_artifacts()[1].title, "other");

    runtime.session_backend_mut().push_output(
        s1,
        "\u{1F4C4} Artifact - Architecture Report\n   open /Users/dev/repo/report.html\n"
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
        DiscoveredArtifactTarget::FilePath("/Users/dev/repo/report.html".into())
    );

    let mut batch = String::new();
    for idx in 0..70 {
        batch.push_str(&format!("/Users/dev/out/item-{idx}.html\n"));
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
        DiscoveredArtifactTarget::FilePath("/Users/dev/out/item-69.html".into())
    );
    assert_eq!(
        runtime.session_artifacts(s2)[MAX_ARTIFACTS_PER_SESSION - 1].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/out/item-6.html".into())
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
        b"Re-emit top local HTML /Users/dev/repo/report.html\n".to_vec(),
    )?;
    let global_promote = runtime.pump_events_detailed_at(400)?;
    assert!(global_promote.chrome_dirty);
    assert_eq!(
        runtime.all_discovered_artifacts()[0].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/repo/report.html".into())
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
        b"/Users/dev/very-long-wrapped-artifact-page.html".to_vec(),
    )?;
    runtime.session_backend_mut().push_output(
        s2,
        b"/Users/dev/background-wrapped-artifact-page.html".to_vec(),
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
            "/Users/dev/very-long-wrapped-artifact-page.html".into()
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
            "/Users/dev/background-wrapped-artifact-page.html".into()
        )
    );

    let after_debounce = 100 + TELEMETRY_POLL_INTERVAL_MS * 3 + SILENCE_DEBOUNCE_MS + 100;
    runtime.pump_events_detailed_at(after_debounce)?;
    assert_eq!(runtime.next_timer_deadline_ms(after_debounce), None);

    runtime
        .session_backend_mut()
        .push_output(s2, b"\n/Users/dev/no-newline-before-exit.html".to_vec())?;
    runtime.session_backend_mut().push_exit(s2, Some(0))?;
    runtime.pump_events_detailed_at(after_debounce + 100)?;
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/no-newline-before-exit.html".into())
    );
    assert_eq!(runtime.next_timer_deadline_ms(after_debounce + 100), None);
    Ok(())
}

#[test]
fn layer2_reconstructed_wrapped_path_evicts_earlier_layer1_broken_tail() -> Result<(), CoreError> {
    let mut runtime = build_sim_runtime(32, 8)?;
    let s1 =
        runtime.spawn_local_session("wrapped-boundary".into(), Some("/Users/dev/work".into()))?;
    runtime.focus_session(s1)?;
    runtime.set_window_focused(false)?;

    runtime.session_backend_mut().push_output(
        s1,
        b"tail /code-buddy/docs/q4-audit.html\r\n/Volumes/Tabletop/Office/code-buddy/docs/q4-audit.html"
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(100)?;
    assert_eq!(runtime.session_artifacts(s1).len(), 1);
    assert_eq!(
        runtime.session_artifacts(s1)[0].target,
        DiscoveredArtifactTarget::FilePath("/code-buddy/docs/q4-audit.html".into())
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
        DiscoveredArtifactTarget::FilePath(
            "/Volumes/Tabletop/Office/code-buddy/docs/q4-audit.html".into()
        )
    );

    let s2 = runtime.spawn_local_session("wrapped-mid".into(), Some("/Users/dev/work".into()))?;
    runtime.focus_session(s2)?;
    runtime.set_window_focused(false)?;
    runtime.session_backend_mut().push_output(
        s2,
        b"frag dy/docs/audit.html\r\n/Volumes/Tabletop/Office/code-buddy/docs/audit.html".to_vec(),
    )?;
    runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 3)?;
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/work/dy/docs/audit.html".into())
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
        DiscoveredArtifactTarget::FilePath(
            "/Volumes/Tabletop/Office/code-buddy/docs/audit.html".into()
        )
    );

    let s3 = runtime.spawn_local_session("keep-legit".into(), Some("/code-buddy".into()))?;
    runtime.focus_session(s3)?;
    runtime.session_backend_mut().push_output(
        s3,
        b"Local ./docs/report.html\r\n/Volumes/Tabletop/Office/code-buddy/docs/report.html"
            .to_vec(),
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
    sim.runtime_mut()
        .register_host(Host::remote_ssh(HostId::new("mini"), "Mac mini", "mini"))?;
    let remote_session = sim.runtime_mut().spawn_session(
        &HostId::new("mini"),
        "mini-agent".into(),
        None,
        Vec::new(),
        Some("/Volumes/Tabletop/Office".into()),
    )?;

    sim.runtime_mut().session_backend_mut().push_output(
        remote_session,
        b"Report: /Volumes/Tabletop/Office/report.html\nPR ignored: https://github.com/constdecimalserrno/code-buddy/pull/133\nHome: $HOME/context/artifacts/dash.html\n".to_vec(),
    )?;
    let mut many_local = String::new();
    for idx in 0..70 {
        many_local.push_str(&format!("/Users/dev/local/item-{idx}.html\n"));
    }
    sim.runtime_mut()
        .session_backend_mut()
        .push_output(local_session, many_local.into_bytes())?;
    sim.runtime_mut().pump_events_detailed_at(100)?;

    let discovered = sim.runtime().session_artifacts(remote_session);
    assert_eq!(discovered.len(), 2);
    assert!(discovered[0].is_remote_file);
    assert_eq!(discovered[0].host_id, HostId::new("mini"));
    assert_eq!(
        discovered[0].target,
        DiscoveredArtifactTarget::FilePath("~/context/artifacts/dash.html".into())
    );
    assert!(discovered[1].is_remote_file);
    assert_eq!(discovered[1].host_id, HostId::new("mini"));
    assert_eq!(
        discovered[1].target,
        DiscoveredArtifactTarget::FilePath("/Volumes/Tabletop/Office/report.html".into())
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
    let oversized_line = format!("{} /Users/dev/truncated.html\n", "x".repeat(3_000));
    let cr_progress_line = format!("{}\r/Users/dev/after-cr.html\n", "progress ".repeat(300));
    let next_line =
        "\x1b[33mfile:///Users/dev/My%20Report.html\x1b[0m and file:///Users/dev/main.rs\n";
    let combined = format!("{oversized_line}{cr_progress_line}{next_line}");
    for chunk in combined.as_bytes().chunks(7) {
        stream_scanner.feed(chunk, &mut candidates);
    }
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates[0].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/after-cr.html".into())
    );
    assert_eq!(
        candidates[1].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/My Report.html".into())
    );

    assert!(code_buddy_core::is_renderable_artifact_path_candidate(
        "/Users/dev/out.html:12:4"
    ));
    assert!(code_buddy_core::is_renderable_artifact_path_candidate(
        "/Users/dev/diagram.svg"
    ));
    assert!(!code_buddy_core::is_renderable_artifact_path_candidate(
        "/Users/dev/lib.rs:12:4"
    ));
    assert!(!code_buddy_core::is_renderable_artifact_path_candidate(
        "~otheruser/out.html"
    ));
    assert!(!code_buddy_core::is_renderable_artifact_path_candidate(
        "~//etc/out.html"
    ));

    let mut runtime = build_sim_runtime(40, 10)?;
    let s1 = runtime.spawn_local_session("s1".into(), None)?;
    let s2 = runtime.spawn_local_session("s2".into(), None)?;
    runtime
        .session_backend_mut()
        .push_output(s1, b"/Users/dev/one.html\n".to_vec())?;
    runtime
        .session_backend_mut()
        .push_output(s2, b"/Users/dev/two.html\n".to_vec())?;
    runtime.pump_events_detailed_at(100)?;

    runtime
        .session_backend_mut()
        .push_output(s2, b"plain log line\n".to_vec())?;
    let second_scan = runtime.pump_events_detailed_at(100 + TELEMETRY_POLL_INTERVAL_MS * 2)?;
    assert!(!second_scan.chrome_dirty);
    assert_eq!(
        runtime.session_artifacts(s2)[0].target,
        DiscoveredArtifactTarget::FilePath("/Users/dev/two.html".into())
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
    let session_id = runtime.spawn_local_session("mini-agent".into(), None)?;
    runtime.focus_session(session_id)?;

    assert_eq!(runtime.latest_discovered_artifact_seq(), 0);

    runtime.session_backend_mut().push_output(
        session_id,
        concat!(
            "Plain html /Users/dev/plain.html\n",
            "\u{1F4C4} Artifact - Q4 Audit\n",
            "   artifact pull mini\n",
            "\u{1F4C4} Artifact - Release Notes\n",
            "   artifact pull mini\n",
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
        "\u{1F4C4} Artifact - Q4 Audit\n   artifact pull mini\n"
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
        "\u{1F4C4} Artifact - Q4 Audit\n   artifact pull mini\n"
            .as_bytes()
            .to_vec(),
    )?;
    runtime.pump_events_detailed_at(300)?;
    assert_eq!(runtime.active_session_artifacts().len(), 3);
    assert_eq!(runtime.latest_discovered_artifact_seq(), 5);

    runtime
        .session_backend_mut()
        .push_output(session_id, b"/Users/dev/upgraded.html\n".to_vec())?;
    runtime.pump_events_detailed_at(400)?;
    assert_eq!(runtime.latest_discovered_artifact_seq(), 6);
    runtime.session_backend_mut().push_output(
        session_id,
        "\u{1F4C4} Artifact - Upgraded Title\n   open /Users/dev/upgraded.html\n"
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
    let session_id = runtime.spawn_local_session("mini-scroll".into(), None)?;
    runtime.focus_session(session_id)?;

    runtime.session_backend_mut().push_output(
        session_id,
        "\u{1F4C4} Artifact - Scrolled Audit\r\n   artifact pull mini\r\nline-1\r\nline-2"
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
