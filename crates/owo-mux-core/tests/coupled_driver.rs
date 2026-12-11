use std::path::Path;

use owo_mux_core::{
    CockpitController, CoreError, CoupledDriverContext, CoupledSurfaceKind, Host, HostId,
    HostKind, OWO_COUPLED_SESSION_ID_ENV, OWO_COUPLED_SURFACE_ENV, OWO_COUPLED_URL_ENV,
    OWO_MUX_CONTROL_SOCK_ENV, OwOUiSurface, OwOUiWebViewTarget, SessionId,
    build_coupled_driver_spawn_spec, resolve_coupled_driver_workspace,
};

fn test_controller() -> Result<(CockpitController, HostId), CoreError> {
    let local_id = HostId::new("local");
    let host = Host {
        id: local_id.clone(),
        label: "Local".to_string(),
        kind: HostKind::Local,
        is_lid_safe: true,
    };
    Ok((CockpitController::new(host), local_id))
}

#[test]
fn all_twelve_coupled_surfaces_round_trip_and_map_from_urls() {
    assert_eq!(CoupledSurfaceKind::ALL.len(), 12);
    for surface in CoupledSurfaceKind::ALL {
        assert_eq!(CoupledSurfaceKind::parse(surface.as_str()), Some(surface));
        assert!(!surface.label().is_empty());
        assert!(!surface.surface_mcp_tools_summary().is_empty());
    }
    assert_eq!(
        CoupledSurfaceKind::from_owo_ui_surface(OwOUiSurface::Pixel),
        CoupledSurfaceKind::Pixel
    );
    assert_eq!(
        CoupledSurfaceKind::from_owo_ui_surface(OwOUiSurface::Engine),
        CoupledSurfaceKind::Engine
    );
    assert_eq!(
        CoupledSurfaceKind::from_owo_ui_surface(OwOUiSurface::Config),
        CoupledSurfaceKind::Control
    );
    assert_eq!(
        CoupledSurfaceKind::from_url("owo-ui://pixel/canvas"),
        CoupledSurfaceKind::Pixel
    );
    assert_eq!(
        CoupledSurfaceKind::from_url("owo-ui://engine/"),
        CoupledSurfaceKind::Engine
    );
    assert_eq!(
        CoupledSurfaceKind::from_url("owo-artifact://local/index.html"),
        CoupledSurfaceKind::Artifact
    );
    assert_eq!(
        CoupledSurfaceKind::from_url("https://example.com/"),
        CoupledSurfaceKind::Browser
    );
}

#[test]
fn coupled_driver_workspace_resolves_session_then_product_then_home_and_rejects_tmp() {
    let home = Path::new("/Users/tester");

    assert_eq!(
        resolve_coupled_driver_workspace(Some("/Users/tester/repo"), Some("/Users/tester/pixel"), Some(home)),
        "/Users/tester/repo"
    );
    assert_eq!(
        resolve_coupled_driver_workspace(Some("/tmp/bad"), Some("/Users/tester/pixel"), Some(home)),
        "/Users/tester/pixel"
    );
    assert_eq!(
        resolve_coupled_driver_workspace(Some("/private/tmp/bad"), Some("/tmp/also-bad"), Some(home)),
        "/Users/tester/.owo/sessions"
    );
    assert_eq!(
        resolve_coupled_driver_workspace(None, None, Some(Path::new("/tmp"))),
        "~/.owo/sessions"
    );
    assert_eq!(
        resolve_coupled_driver_workspace(None, None, None),
        "~/.owo/sessions"
    );
}

#[test]
fn spawn_spec_injects_exact_env_vars_and_surface_specific_prompts() {
    let cases = [
        (CoupledSurfaceKind::Pixel, "owo-ui://pixel/", "OwO Pixel MCP"),
        (CoupledSurfaceKind::Engine, "owo-ui://engine/", "OwO Engine MCP"),
        (CoupledSurfaceKind::Print, "owo-ui://print/", "OwO Print MCP"),
        (CoupledSurfaceKind::Artifact, "owo-artifact://local/demo.html", "artifact inspection"),
        (CoupledSurfaceKind::Browser, "http://127.0.0.1:3000/", "browser.*"),
    ];

    for (idx, (surface, url, expected_tool_hint)) in cases.into_iter().enumerate() {
        let sid = SessionId::new(100 + idx as u64);
        let ctx = CoupledDriverContext {
            session_id: sid,
            surface,
            url: url.to_string(),
            control_socket_path: Some("/Users/tester/.owo/mux/control.sock".to_string()),
            session_title: surface.label().to_string(),
            session_cwd: None,
            product_workspace: None,
        };
        let spec = build_coupled_driver_spawn_spec(&ctx, Some(Path::new("/Users/tester")));
        assert_eq!(
            spec.env.get(OWO_COUPLED_SESSION_ID_ENV).map(String::as_str),
            Some(sid.raw().to_string().as_str())
        );
        assert_eq!(
            spec.env.get(OWO_COUPLED_SURFACE_ENV).map(String::as_str),
            Some(surface.as_str())
        );
        assert_eq!(
            spec.env.get(OWO_COUPLED_URL_ENV).map(String::as_str),
            Some(url)
        );
        assert_eq!(
            spec.env.get(OWO_MUX_CONTROL_SOCK_ENV).map(String::as_str),
            Some("/Users/tester/.owo/mux/control.sock")
        );
        assert_eq!(spec.working_directory, "/Users/tester/.owo/sessions");
        assert!(spec.context_prompt.contains(&sid.raw().to_string()));
        assert!(spec.context_prompt.contains("browser.navigate"));
        assert!(spec.context_prompt.contains(expected_tool_hint));
    }
}

#[test]
fn controller_tracks_one_to_one_coupled_drivers_swaps_on_focus_and_cleans_up_on_close()
-> Result<(), CoreError> {
    let (mut controller, local_id) = test_controller()?;

    let term_id = controller.create_session(&local_id, "Shell".into(), None)?;
    let global_helper_id = controller.create_session(&local_id, "OwO Helper".into(), None)?;
    controller.set_session_helper(global_helper_id, true)?;
    controller.focus_session(term_id)?;
    assert_eq!(controller.helper_session_id(), Some(global_helper_id));
    assert_eq!(controller.global_helper_session_id(), Some(global_helper_id));

    let (pixel_id, _) =
        controller.open_webview_session(&local_id, OwOUiWebViewTarget::new(OwOUiSurface::Pixel, None)?)?;
    let pixel_driver_id = controller.create_session(&local_id, "Agent Driver · OwO Pixel".into(), None)?;
    controller.bind_coupled_driver(pixel_id, pixel_driver_id)?;
    controller.focus_session(pixel_id)?;

    let (engine_id, _) =
        controller.open_webview_session(&local_id, OwOUiWebViewTarget::new(OwOUiSurface::Engine, None)?)?;
    let engine_driver_id = controller.create_session(&local_id, "Agent Driver · OwO Engine".into(), None)?;
    controller.bind_coupled_driver(engine_id, engine_driver_id)?;
    controller.focus_session(engine_id)?;

    assert_eq!(controller.coupled_driver_session_id(pixel_id), Some(pixel_driver_id));
    assert_eq!(controller.coupled_driver_session_id(engine_id), Some(engine_driver_id));
    assert_ne!(pixel_driver_id, engine_driver_id);

    assert_eq!(controller.helper_session_id(), Some(engine_driver_id));
    controller.focus_session(pixel_id)?;
    assert_eq!(controller.helper_session_id(), Some(pixel_driver_id));
    controller.focus_session(term_id)?;
    assert_eq!(controller.helper_session_id(), Some(global_helper_id));

    let helper_ids = controller.helper_session_ids();
    assert!(helper_ids.contains(&global_helper_id));
    assert!(helper_ids.contains(&pixel_driver_id));
    assert!(helper_ids.contains(&engine_driver_id));

    let unbound = controller.unbind_coupled_driver(pixel_id);
    assert_eq!(unbound, Some(pixel_driver_id));
    controller.close_session(pixel_id)?;
    controller.close_session(pixel_driver_id)?;
    assert_eq!(controller.coupled_driver_session_id(pixel_id), None);
    assert_eq!(controller.coupled_driver_session_id(engine_id), Some(engine_driver_id));
    assert_eq!(controller.global_helper_session_id(), Some(global_helper_id));

    Ok(())
}
