//! Unit and real `AF_UNIX` integration tests for `owo_ui` (`#298`).

use std::fs;
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use owo_mux_core::{
    CenterStageView, CoreError, OWO_UI_MAX_POST_BODY_BYTES, OWO_UI_STRICT_CSP, OpenCenterTabList,
    OwOUiSurface, OwOUiWebViewTarget, SessionId, SidebarMenuTarget, ThemeColors, ThemePreset,
    build_owo_artifact_uri, build_sidebar_menu_items, default_owo_ui_socket_path_from,
    default_owo_ui_socket_path_with, fetch_owo_ui_unix_socket, format_owo_ui_http_request, is_owo_ui_socket_unavailable_error,
    parse_owo_artifact_request_path, parse_owo_ui_http_response, parse_owo_ui_request_target,
    render_owo_ui_offline_fallback_html, resolve_owo_cli_binary_in, resolve_scoped_artifact_file,
    validate_owo_ui_route_path,
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir();
        let path = base.join(format!("owo-ui-{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&path)?;
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn surface_enum_roundtrips_all_eleven_variants_and_rejects_unknowns() {
    assert_eq!(OwOUiSurface::ALL.len(), 13);
    assert_eq!(OwOUiSurface::parse("pixel"), Some(OwOUiSurface::Pixel));
    assert_eq!(OwOUiSurface::Pixel.label(), "OwO Pixel");
    assert_eq!(OwOUiSurface::Pixel.uri(), "owo-ui://pixel/");
    assert_eq!(OwOUiSurface::parse("engine"), Some(OwOUiSurface::Engine));
    assert_eq!(OwOUiSurface::Engine.label(), "OwO Engine");
    assert_eq!(OwOUiSurface::Engine.uri(), "owo-ui://engine/");
    assert_eq!(OwOUiSurface::parse("macros"), Some(OwOUiSurface::Macros));
    assert_eq!(OwOUiSurface::Macros.label(), "OwO Macros");
    assert_eq!(OwOUiSurface::parse("maker"), Some(OwOUiSurface::Maker));
    assert_eq!(OwOUiSurface::Maker.label(), "OwO Maker");
    assert_eq!(OwOUiSurface::Hardware.label(), "OwO Hardware");
    assert_eq!(OwOUiSurface::parse("print"), Some(OwOUiSurface::Print));
    assert_eq!(OwOUiSurface::parse("room"), Some(OwOUiSurface::Room));
    assert_eq!(OwOUiSurface::Room.label(), "OwO Room");
    assert_eq!(OwOUiSurface::Room.uri(), "owo-ui://room/");
    for surface in OwOUiSurface::ALL {
        assert_eq!(OwOUiSurface::parse(surface.as_str()), Some(surface));
        assert_eq!(
            OwOUiSurface::parse(&surface.as_str().to_ascii_uppercase()),
            Some(surface)
        );
        assert_eq!(OwOUiSurface::from_json(&surface.to_json()), Some(surface));
        assert_eq!(surface.uri(), format!("owo-ui://{}/", surface.as_str()));
        assert!(!surface.label().is_empty());
    }
    assert_eq!(OwOUiSurface::parse(""), None);
    assert_eq!(OwOUiSurface::parse("http://example.com"), None);
    assert_eq!(OwOUiSurface::parse("admin"), None);
    assert_eq!(OwOUiSurface::parse("studio"), None);
    assert_eq!(OwOUiSurface::parse("mux/extra"), None);
}

#[test]
fn center_stage_view_helpers_and_json_serialization() -> Result<(), CoreError> {
    let terminal = CenterStageView::Terminal;
    assert!(terminal.is_terminal());
    assert_eq!(terminal.surface(), None);
    assert_eq!(terminal.artifact_path(), None);
    assert_eq!(terminal.kind_str(), "terminal");
    assert_eq!(terminal.title(), "Terminal");
    let term_json = terminal.to_json();
    assert_eq!(
        term_json.get("kind").and_then(|v| v.as_str()),
        Some("terminal")
    );

    let ui = CenterStageView::WebViewSession {
        session_id: SessionId::new(7),
        target: OwOUiWebViewTarget::new(OwOUiSurface::Print, Some("jobs"))?,
    };
    assert!(!ui.is_terminal());
    assert_eq!(ui.surface(), Some(OwOUiSurface::Print));
    assert_eq!(ui.kind_str(), "webview_session");
    assert_eq!(ui.title(), "OwO Print · jobs");
    let ui_json = ui.to_json();
    assert_eq!(
        ui_json.get("surface").and_then(|v| v.as_str()),
        Some("print")
    );
    assert_eq!(ui_json.get("path").and_then(|v| v.as_str()), Some("jobs"));
    assert_eq!(ui_json.get("session_id").and_then(|v| v.as_i64()), Some(7));

    let artifact = CenterStageView::Artifact {
        path: PathBuf::from("/workspace/report.html"),
        title: "Audit Report".to_string(),
    };
    assert!(!artifact.is_terminal());
    assert_eq!(artifact.surface(), None);
    assert_eq!(
        artifact.artifact_path(),
        Some(Path::new("/workspace/report.html"))
    );
    assert_eq!(artifact.kind_str(), "artifact");
    assert_eq!(artifact.title(), "Audit Report");
    let art_json = artifact.to_json();
    assert_eq!(
        art_json.get("artifact_path").and_then(|v| v.as_str()),
        Some("/workspace/report.html")
    );
    Ok(())
}

#[test]
fn webview_target_validates_route_path_and_builds_client_side_route_uri() -> Result<(), CoreError> {
    let bare = OwOUiWebViewTarget::new(OwOUiSurface::Mux, None)?;
    assert_eq!(bare.path, None);
    assert_eq!(bare.uri(), "owo-ui://mux/");
    assert_eq!(bare.title(), "Settings");
    assert_eq!(
        OwOUiWebViewTarget::new(OwOUiSurface::Mux, Some("  "))?,
        bare
    );

    let deep = OwOUiWebViewTarget::new(OwOUiSurface::Hardware, Some("setup/keys_2-a"))?;
    assert_eq!(deep.path.as_deref(), Some("setup/keys_2-a"));
    assert_eq!(deep.uri(), "owo-ui://hardware/#/setup/keys_2-a");
    assert_eq!(deep.title(), "OwO Hardware · setup/keys_2-a");
    assert_eq!(
        parse_owo_ui_request_target(&deep.uri())?,
        (OwOUiSurface::Hardware, "/hardware".to_string())
    );
    assert_eq!(OwOUiWebViewTarget::from_json(&deep.to_json()), Some(deep));

    let macros_setup = OwOUiWebViewTarget::new(OwOUiSurface::Macros, Some("setup"))?;
    assert_eq!(macros_setup.uri(), "owo-ui://macros/#/setup");
    assert_eq!(macros_setup.title(), "OwO Macros · setup");
    assert_eq!(
        parse_owo_ui_request_target(&macros_setup.uri())?,
        (OwOUiSurface::Macros, "/macros".to_string())
    );
    assert_eq!(
        OwOUiWebViewTarget::from_json(&macros_setup.to_json()),
        Some(macros_setup)
    );

    let maker_dfm = OwOUiWebViewTarget::new(OwOUiSurface::Maker, Some("dfm"))?;
    assert_eq!(maker_dfm.uri(), "owo-ui://maker/#/dfm");
    assert_eq!(maker_dfm.title(), "OwO Maker · dfm");
    assert_eq!(
        parse_owo_ui_request_target(&maker_dfm.uri())?,
        (OwOUiSurface::Maker, "/maker".to_string())
    );
    assert_eq!(
        OwOUiWebViewTarget::from_json(&maker_dfm.to_json()),
        Some(maker_dfm)
    );

    for bad in [
        "..",
        "a/../b",
        "./a",
        "/jobs",
        "jobs/",
        "a//b",
        "https://evil.example",
        "javascript:alert(1)",
        "a%2fb",
        "a\\b",
        "a b",
        "a?x=1",
        "a#b",
        "jöbs",
        &"a".repeat(129),
    ] {
        assert!(validate_owo_ui_route_path(bad).is_err(), "accepted {bad:?}");
        assert!(OwOUiWebViewTarget::new(OwOUiSurface::Print, Some(bad)).is_err());
    }
    assert_eq!(
        validate_owo_ui_route_path(&"a".repeat(128))?,
        "a".repeat(128)
    );
    Ok(())
}

#[test]
fn parse_owo_ui_request_target_maps_valid_uris_and_fails_closed_on_attacks() -> Result<(), CoreError>
{
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://mux")?,
        (OwOUiSurface::Mux, "/mux".to_string())
    );
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://config/")?,
        (OwOUiSurface::Config, "/config".to_string())
    );
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://speak/?tab=vault")?,
        (OwOUiSurface::Speak, "/speak?tab=vault".to_string())
    );
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://mux/tokens/tokens.css")?,
        (OwOUiSurface::Mux, "/tokens/tokens.css".to_string())
    );
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://approve/api/approve/list?limit=10")?,
        (
            OwOUiSurface::Approve,
            "/api/approve/list?limit=10".to_string()
        )
    );
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://hardware/#section-1")?,
        (OwOUiSurface::Hardware, "/hardware".to_string())
    );
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://macros/")?,
        (OwOUiSurface::Macros, "/macros".to_string())
    );
    assert_eq!(
        parse_owo_ui_request_target("owo-ui://maker/")?,
        (OwOUiSurface::Maker, "/maker".to_string())
    );

    let rejected = [
        "",
        "http://mux/",
        "https://example.com/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,hi",
        "owo-ui://",
        "owo-ui:///mux",
        "owo-ui://unknown/",
        "owo-ui://mux:8080/",
        "owo-ui://user@mux/",
        "owo-ui://mux/../secret",
        "owo-ui://mux/tokens/../../etc/passwd",
        "owo-ui://mux/%2e%2e/secret",
        "owo-ui://mux/%2E%2E/secret",
        "owo-ui://mux/%2fetc/passwd",
        "owo-ui://mux/%5cetc/passwd",
        "owo-ui://mux/a%00b",
        "owo-ui://mux\\secret",
        "owo-ui://mux/\r\nX-Injected: 1",
        "owo-ui://mux/\0",
    ];
    for uri in rejected {
        assert!(
            parse_owo_ui_request_target(uri).is_err(),
            "URI `{uri}` must be rejected fail-closed"
        );
    }
    Ok(())
}

#[test]
fn scoped_owo_artifact_uri_and_symlink_escape_checks() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("artifact-scope")?;
    let outside = TempDir::new("artifact-outside")?;
    let nested = dir.path().join("assets");
    fs::create_dir_all(&nested)?;
    let html_file = dir.path().join("my report.html");
    fs::write(&html_file, "<h1>Report</h1>")?;
    let css_file = nested.join("style.css");
    fs::write(&css_file, "body{}")?;
    let secret_file = outside.path().join("secret.txt");
    fs::write(&secret_file, "top-secret")?;

    let uri = build_owo_artifact_uri("my report.html");
    assert_eq!(uri, "owo-artifact://local/my%20report.html");
    let rel = parse_owo_artifact_request_path(&uri)?;
    assert_eq!(rel, "my report.html");
    let (resolved, mime) = resolve_scoped_artifact_file(dir.path(), &rel)?;
    assert_eq!(resolved, fs::canonicalize(&html_file)?);
    assert_eq!(mime, "text/html; charset=utf-8");

    let (resolved_css, css_mime) = resolve_scoped_artifact_file(dir.path(), "assets/style.css")?;
    assert_eq!(resolved_css, fs::canonicalize(&css_file)?);
    assert_eq!(css_mime, "text/css; charset=utf-8");

    assert!(parse_owo_artifact_request_path("owo-artifact://evil/index.html").is_err());
    assert!(parse_owo_artifact_request_path("owo-artifact://local/../secret.txt").is_err());
    assert!(parse_owo_artifact_request_path("owo-artifact://local/%2e%2e/secret.txt").is_err());
    assert!(parse_owo_artifact_request_path("http://127.0.0.1/index.html").is_err());

    #[cfg(unix)]
    {
        let escaped_link = dir.path().join("escape.html");
        symlink(&secret_file, &escaped_link)?;
        assert!(resolve_scoped_artifact_file(dir.path(), "escape.html").is_err());
    }
    Ok(())
}

#[test]
fn resolve_owo_cli_binary_checks_only_trusted_locations() -> Result<(), Box<dyn std::error::Error>>
{
    let home = TempDir::new("cli-home")?;
    let brew_dir = TempDir::new("cli-brew")?;
    let brew_bin = brew_dir.path().join("owo");

    assert_eq!(
        resolve_owo_cli_binary_in(Some(home.path()), Some(&brew_bin)),
        None
    );

    fs::write(&brew_bin, "#!/bin/sh\n")?;
    #[cfg(unix)]
    fs::set_permissions(&brew_bin, fs::Permissions::from_mode(0o644))?;
    #[cfg(unix)]
    assert_eq!(
        resolve_owo_cli_binary_in(Some(home.path()), Some(&brew_bin)),
        None
    );

    #[cfg(unix)]
    fs::set_permissions(&brew_bin, fs::Permissions::from_mode(0o755))?;
    assert_eq!(
        resolve_owo_cli_binary_in(Some(home.path()), Some(&brew_bin)),
        Some(brew_bin.clone())
    );

    let local_bin = home.path().join(".local/bin/owo");
    if let Some(parent) = local_bin.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&local_bin, "#!/bin/sh\n")?;
    #[cfg(unix)]
    fs::set_permissions(&local_bin, fs::Permissions::from_mode(0o755))?;
    assert_eq!(
        resolve_owo_cli_binary_in(Some(home.path()), Some(&brew_bin)),
        Some(local_bin)
    );
    Ok(())
}

#[test]
fn default_socket_path_uses_canonical_app_support_location() {
    let home = Path::new("/Users/tester");
    let sock = default_owo_ui_socket_path_from(Some(home), None);
    assert_eq!(
        sock,
        Some(PathBuf::from(
            "/Users/tester/Library/Application Support/owo/ui.sock"
        ))
    );
}

#[test]
fn default_socket_path_follows_spec_2_1_order_and_darwin_temp_fallback() {
    let runtime = Path::new("/Users/tester/.owo-run");
    let short_home = Path::new("/Users/tester");
    let darwin_tmp = Path::new("/var/folders/aa/bb/T");

    // 1. $OWO_RUNTIME_DIR/ui.sock takes precedence when <= 103 bytes.
    assert_eq!(
        default_owo_ui_socket_path_with(Some(runtime), Some(short_home), Some(darwin_tmp), None),
        Some(PathBuf::from("/Users/tester/.owo-run/ui.sock"))
    );

    // 2. ~/Library/Application Support/owo/ui.sock when $OWO_RUNTIME_DIR is absent and <= 103 B.
    assert_eq!(
        default_owo_ui_socket_path_with(None, Some(short_home), Some(darwin_tmp), None),
        Some(PathBuf::from(
            "/Users/tester/Library/Application Support/owo/ui.sock"
        ))
    );

    // 3. Long $HOME (> 61 B -> SUN_LEN > 103) falls back to <confstr(_CS_DARWIN_USER_TEMP_DIR)>/owo/ui.sock.
    let long_home = PathBuf::from(format!("/Users/{}", "a".repeat(70)));
    assert!(
        long_home
            .join("Library/Application Support/owo/ui.sock")
            .to_str()
            .is_some_and(|s| s.len() > 103)
    );
    assert_eq!(
        default_owo_ui_socket_path_with(None, Some(&long_home), Some(darwin_tmp), None),
        Some(PathBuf::from("/var/folders/aa/bb/T/owo/ui.sock"))
    );

    // 4. Relative or > 103 B $OWO_RUNTIME_DIR falls through to step 2 ($HOME) before step 3.
    assert_eq!(
        default_owo_ui_socket_path_with(
            Some(Path::new("relative/run")),
            Some(short_home),
            Some(darwin_tmp),
            None
        ),
        Some(PathBuf::from(
            "/Users/tester/Library/Application Support/owo/ui.sock"
        ))
    );

    // 5. Rejects /tmp, //tmp, and /private/tmp fallbacks fail-closed.
    assert_eq!(
        default_owo_ui_socket_path_with(None, Some(&long_home), Some(Path::new("/tmp")), None),
        None
    );
    assert_eq!(
        default_owo_ui_socket_path_with(None, Some(&long_home), Some(Path::new("//tmp")), None),
        None
    );
    assert_eq!(
        default_owo_ui_socket_path_with(
            None,
            Some(&long_home),
            Some(Path::new("/private/tmp")),
            None
        ),
        None
    );
}

#[test]
fn http_request_and_response_framing_enforces_limits_and_csp() -> Result<(), CoreError> {
    let get_req = format_owo_ui_http_request(OwOUiSurface::Mux, "GET", "/mux", None, &[])?;
    let get_str =
        std::str::from_utf8(&get_req).map_err(|err| CoreError::backend("utf8", err.to_string()))?;
    assert!(get_str.starts_with("GET /mux HTTP/1.1\r\n"));
    assert!(get_str.contains("Host: owo-ui\r\n"));
    assert!(get_str.contains("Origin: owo-ui://mux\r\n"));
    assert!(get_str.contains("Connection: close\r\n"));

    let post_req = format_owo_ui_http_request(
        OwOUiSurface::Config,
        "POST",
        "/api/config/set",
        Some("application/json"),
        br#"{"key":"theme"}"#,
    )?;
    let post_str = std::str::from_utf8(&post_req)
        .map_err(|err| CoreError::backend("utf8", err.to_string()))?;
    assert!(post_str.contains("Content-Length: 15\r\n"));
    assert!(post_str.contains("Content-Type: application/json\r\n"));
    assert!(post_str.ends_with(r#"{"key":"theme"}"#));

    assert!(format_owo_ui_http_request(OwOUiSurface::Mux, "DELETE", "/mux", None, &[]).is_err());
    assert!(format_owo_ui_http_request(OwOUiSurface::Mux, "GET", "/mux", None, b"body").is_err());
    let oversized = vec![b'a'; OWO_UI_MAX_POST_BODY_BYTES + 1];
    assert!(
        format_owo_ui_http_request(
            OwOUiSurface::Mux,
            "POST",
            "/api/config/set",
            None,
            &oversized
        )
        .is_err()
    );

    let parsed = parse_owo_ui_http_response(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 5\r\n\r\nhello",
    )?;
    assert_eq!(parsed.status, 200);
    assert_eq!(parsed.content_type, "text/html; charset=utf-8");
    assert_eq!(parsed.csp, OWO_UI_STRICT_CSP);
    assert_eq!(parsed.body, b"hello");

    assert!(parse_owo_ui_http_response(b"not-http").is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn fetch_owo_ui_unix_socket_roundtrips_get_and_post_and_fails_closed_on_bad_modes()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("sock-roundtrip")?;
    let sock_path = dir.path().join("ui.sock");

    let missing_err =
        match fetch_owo_ui_unix_socket(&sock_path, OwOUiSurface::Mux, "GET", "/mux", None, &[]) {
            Ok(_) => return Err("missing socket must fail".into()),
            Err(err) => err,
        };
    assert!(is_owo_ui_socket_unavailable_error(&missing_err));

    let listener = UnixListener::bind(&sock_path)?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o644))?;
    let bad_mode_err =
        match fetch_owo_ui_unix_socket(&sock_path, OwOUiSurface::Mux, "GET", "/mux", None, &[]) {
            Ok(_) => return Err("0644 socket must fail closed".into()),
            Err(err) => err,
        };
    assert!(!is_owo_ui_socket_unavailable_error(&bad_mode_err));

    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))?;
    let bad_dir_err =
        match fetch_owo_ui_unix_socket(&sock_path, OwOUiSurface::Mux, "GET", "/mux", None, &[]) {
            Ok(_) => return Err("0755 parent dir must fail closed".into()),
            Err(err) => err,
        };
    assert!(!is_owo_ui_socket_unavailable_error(&bad_dir_err));

    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    let link_path = dir.path().join("link.sock");
    symlink(&sock_path, &link_path)?;
    let link_err =
        match fetch_owo_ui_unix_socket(&link_path, OwOUiSurface::Mux, "GET", "/mux", None, &[]) {
            Ok(_) => return Err("symlink socket must fail closed".into()),
            Err(err) => err,
        };
    assert!(!is_owo_ui_socket_unavailable_error(&link_err));

    let server_handle = thread::spawn(move || -> Result<Vec<String>, std::io::Error> {
        let mut received = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept()?;
            let mut req_buf = Vec::new();
            stream.read_to_end(&mut req_buf)?;
            let req_text = String::from_utf8_lossy(&req_buf).into_owned();
            let resp = if req_text.starts_with("POST /api/theme ") {
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 12\r\n\r\n<h1>Mux</h1>"
            };
            received.push(req_text);
            stream.write_all(resp.as_bytes())?;
            stream.flush()?;
        }
        Ok(received)
    });

    let get_resp =
        fetch_owo_ui_unix_socket(&sock_path, OwOUiSurface::Mux, "GET", "/mux", None, &[])?;
    assert_eq!(get_resp.status, 200);
    assert_eq!(get_resp.content_type, "text/html; charset=utf-8");
    assert_eq!(get_resp.csp, OWO_UI_STRICT_CSP);
    assert_eq!(get_resp.body, b"<h1>Mux</h1>");

    let post_resp = fetch_owo_ui_unix_socket(
        &sock_path,
        OwOUiSurface::Mux,
        "POST",
        "/api/theme",
        Some("application/json"),
        br#"{"preset":"nord"}"#,
    )?;
    assert_eq!(post_resp.status, 200);
    assert_eq!(post_resp.content_type, "application/json");
    assert_eq!(post_resp.csp, OWO_UI_STRICT_CSP);
    assert_eq!(post_resp.body, br#"{"ok":true}"#);

    let received = server_handle
        .join()
        .map_err(|_| "server thread panicked")??;
    assert_eq!(received.len(), 2);
    assert!(received[0].contains("Origin: owo-ui://mux\r\n"));
    assert!(received[1].contains("Content-Length: 17\r\n"));
    Ok(())
}

#[test]
fn offline_fallback_html_is_self_contained_theme_matched_and_escaped() {
    let html = render_owo_ui_offline_fallback_html(
        OwOUiSurface::Mux,
        ThemeColors::from_preset(ThemePreset::Nord),
        "socket <missing> & \"offline\"",
    );
    assert!(!html.contains("<script"));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
    assert!(html.contains("socket &lt;missing&gt; &amp; &quot;offline&quot;"));
    assert!(html.contains("owo-ui://mux/"));
    assert!(html.contains("Settings is offline"));
}

#[test]
fn open_center_tabs_hold_only_artifacts_and_project_ephemeral_sidebar_menu_items() {
    let mut tabs = OpenCenterTabList::new();
    assert!(tabs.is_empty());
    assert_eq!(tabs.len(), 0);
    assert!(build_sidebar_menu_items(tabs.tabs(), &CenterStageView::Terminal).is_empty());

    assert!(!tabs.open(CenterStageView::Terminal));
    let webview_session = CenterStageView::WebViewSession {
        session_id: SessionId::new(3),
        target: OwOUiWebViewTarget {
            surface: OwOUiSurface::Mux,
            path: None,
        },
    };
    assert!(!tabs.open(webview_session.clone()));
    assert!(tabs.is_empty());
    assert!(build_sidebar_menu_items(tabs.tabs(), &webview_session).is_empty());

    let artifact_a = CenterStageView::Artifact {
        path: PathBuf::from("/workspace/plan.html"),
        title: "Plan Preview".to_string(),
    };
    let artifact_b = CenterStageView::Artifact {
        path: PathBuf::from("/workspace/report.html"),
        title: "Audit Report".to_string(),
    };
    assert!(tabs.open(artifact_a.clone()));
    assert!(tabs.open(artifact_b.clone()));
    assert!(!tabs.open(CenterStageView::Artifact {
        path: PathBuf::from("/workspace/plan.html"),
        title: "Plan Preview v2".to_string(),
    }));
    assert_eq!(tabs.len(), 2);

    let with_artifacts = build_sidebar_menu_items(tabs.tabs(), &artifact_b);
    assert_eq!(with_artifacts.len(), 2);
    assert_eq!(with_artifacts[0].label, "Plan Preview v2");
    assert_eq!(with_artifacts[1].label, "Audit Report");
    assert_ne!(with_artifacts[0].id, with_artifacts[1].id);
    assert!(!with_artifacts[0].active);
    assert!(with_artifacts[1].active);
    assert!(with_artifacts[0].target.is_closable_tab());
    assert!(
        !SidebarMenuTarget::ConfiguredApp {
            app_id: "viewer".into()
        }
        .is_closable_tab()
    );

    let close_a = SidebarMenuTarget::ActiveArtifact {
        path: PathBuf::from("/workspace/plan.html"),
        title: String::new(),
    };
    assert!(tabs.close_target(&close_a));
    assert!(!tabs.close_target(&close_a));
    assert!(!tabs.close_target(&SidebarMenuTarget::ConfiguredApp {
        app_id: "viewer".into()
    }));
    assert_eq!(tabs.len(), 1);

    assert!(tabs.close_artifacts());
    assert!(tabs.is_empty());
    assert!(!tabs.close_view(&artifact_a));
    assert!(build_sidebar_menu_items(tabs.tabs(), &CenterStageView::Terminal).is_empty());
}

#[test]
fn sidebar_app_menu_items_are_empty_by_default_and_track_active_external_session()
-> Result<(), Box<dyn std::error::Error>> {
    let empty = owo_mux_core::build_sidebar_app_menu_items(&[], &[], None);
    assert!(empty.is_empty());

    let apps = owo_mux_core::parse_mux_apps_toml(
        r#"
[mux.apps.viewer]
title = "Sample Viewer"
command = "/Applications/SampleViewer.app"
bundle_id = "com.example.viewer"
"#,
    )?;
    let local_id = owo_mux_core::HostId::new("local");
    let mut controller =
        owo_mux_core::CockpitController::new(owo_mux_core::Host::local(local_id.clone(), "Local"));
    let items_idle = owo_mux_core::build_sidebar_app_menu_items(&apps, controller.sessions(), None);
    assert_eq!(items_idle.len(), 1);
    assert_eq!(items_idle[0].label, "Sample Viewer");
    assert_eq!(
        items_idle[0].target,
        SidebarMenuTarget::ConfiguredApp {
            app_id: "viewer".into()
        }
    );
    assert!(!items_idle[0].active);
    assert!(items_idle[0].tooltip.contains("Launch App"));

    let target =
        owo_mux_core::ExternalAppTarget::new(Some("com.example.viewer".into()), None, None, None)?;
    let ext_id = controller.register_external_app_session(
        &local_id,
        "Sample Viewer".into(),
        target,
        None,
    )?;
    let items_active =
        owo_mux_core::build_sidebar_app_menu_items(&apps, controller.sessions(), Some(ext_id));
    assert!(items_active[0].active);
    assert!(items_active[0].tooltip.contains("Focus App"));
    Ok(())
}

#[test]
fn mux_built_in_surface_round_trips_and_parses_uris() -> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{
        CenterStageView, MuxBuiltInSurface, center_view_for_session,
        encode_built_in_webview_update_script, parse_owo_mux_request_surface,
        render_built_in_surface_html,
    };

    for (surface, slug, title, route) in [
        (MuxBuiltInSurface::Kanban, "kanban", "Kanban", "/kanban"),
        (
            MuxBuiltInSurface::SystemMonitor,
            "system-monitor",
            "System Monitor",
            "/system-monitor",
        ),
        (
            MuxBuiltInSurface::SessionTracker,
            "session-tracker",
            "Session Tracker",
            "/session-tracker",
        ),
        (MuxBuiltInSurface::Ambient, "ambient", "Ambient", "/ambient"),
    ] {
        assert_eq!(surface.slug(), slug);
        assert_eq!(surface.as_str(), slug);
        assert_eq!(surface.title(), title);
        assert_eq!(surface.label(), title);
        assert_eq!(surface.route(), route);
        assert_eq!(surface.uri(), format!("owo-mux://{slug}/"));
        assert_eq!(MuxBuiltInSurface::parse(slug), Some(surface));
        assert_eq!(
            MuxBuiltInSurface::from_json(&surface.to_json()),
            Some(surface)
        );
        assert_eq!(parse_owo_mux_request_surface(&surface.uri())?, surface);
        assert_eq!(
            parse_owo_mux_request_surface(&format!("owo-mux://{slug}")),
            Ok(surface)
        );

        let html =
            render_built_in_surface_html(surface, ThemeColors::from_preset(ThemePreset::Midnight));
        assert!(html.contains(&format!("data-owo-surface=\"{slug}\"")));
        assert!(html.contains("--owo-bg-window:"));
        assert!(html.contains("window.__owoMuxUpdate"));
        assert!(html.contains("window.ipc.postMessage"));
    }

    for bad_uri in [
        "",
        "https://example.com/",
        "owo-ui://mux/",
        "owo-mux://unknown/",
        "owo-mux://kanban/../secret",
        "owo-mux://kanban/subpath",
        "owo-mux://user@kanban/",
        "owo-mux://kanban:8080/",
        "owo-mux://kanban/%2e%2e",
        "owo-mux:// kanban /",
        "owo-mux://kanban/\n",
    ] {
        assert!(
            parse_owo_mux_request_surface(bad_uri).is_err(),
            "expected failure for `{bad_uri}`"
        );
    }

    let local = owo_mux_core::HostId::new("local");
    let mut controller =
        owo_mux_core::CockpitController::new(owo_mux_core::Host::local(local.clone(), "Local"));
    let (sid, _) = controller.open_built_in_webview_session(&local, MuxBuiltInSurface::Kanban)?;
    let view = center_view_for_session(controller.session(sid));
    assert_eq!(
        view,
        CenterStageView::BuiltInWebViewSession {
            session_id: sid,
            surface: MuxBuiltInSurface::Kanban,
        }
    );
    assert_eq!(view.built_in_surface(), Some(MuxBuiltInSurface::Kanban));
    assert_eq!(view.webview_session_id(), Some(sid));
    assert_eq!(view.kind_str(), "built_in_webview_session");
    assert_eq!(view.title(), "Kanban");
    let json = view.to_json();
    assert_eq!(
        json.get("kind").and_then(|v| v.as_str()),
        Some("built_in_webview_session")
    );
    assert_eq!(
        json.get("built_in_surface").and_then(|v| v.as_str()),
        Some("kanban")
    );
    assert_eq!(
        json.get("session_id").and_then(|v| v.as_u64()),
        Some(sid.raw())
    );

    let mut payload = std::collections::BTreeMap::new();
    payload.insert(
        "text".into(),
        owo_mux_core::JsonValue::String("a\u{2028}b</script>".into()),
    );
    let script = encode_built_in_webview_update_script(&owo_mux_core::JsonValue::Object(payload));
    assert!(script.starts_with("window.__owoMuxUpdate && window.__owoMuxUpdate("));
    assert!(!script.contains('\u{2028}'));
    assert!(!script.contains("</script>"));
    Ok(())
}

#[test]
fn built_in_webview_ipc_message_parses_validates_and_round_trips()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{BuiltInWebViewMessage, JsonValue, MuxBuiltInSurface, SessionId};

    let cases = [
        BuiltInWebViewMessage::Ready {
            surface: MuxBuiltInSurface::Kanban,
        },
        BuiltInWebViewMessage::RequestRefresh {
            surface: MuxBuiltInSurface::SystemMonitor,
        },
        BuiltInWebViewMessage::FocusSession {
            session_id: SessionId::new(42),
        },
        BuiltInWebViewMessage::CloseSurface {
            surface: MuxBuiltInSurface::SessionTracker,
        },
        BuiltInWebViewMessage::Action {
            surface: MuxBuiltInSurface::Kanban,
            name: "filter_tickets".into(),
            payload: JsonValue::String("frontier".into()),
        },
    ];
    for msg in cases {
        let raw = msg.to_json().to_json_string();
        assert_eq!(BuiltInWebViewMessage::from_json_str(&raw)?, msg);
    }

    for invalid in [
        "not json",
        "[]",
        "{}",
        r#"{"type":"unknown","surface":"kanban"}"#,
        r#"{"type":"ready","surface":"bogus"}"#,
        r#"{"type":"focus_session","session_id":0}"#,
        r#"{"type":"action","surface":"kanban","name":"Bad Name!"}"#,
        r#"{"type":"action","surface":"kanban","name":""}"#,
    ] {
        assert!(
            BuiltInWebViewMessage::from_json_str(invalid).is_err(),
            "expected error for `{invalid}`"
        );
    }
    Ok(())
}

#[test]
fn kanban_webview_action_parses_valid_actions_and_rejects_unsafe_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;

    use owo_mux_core::{JsonValue, KanbanWebViewAction, TicketId};

    assert_eq!(
        KanbanWebViewAction::from_built_in_action("toggle_repo_scope", &JsonValue::Null)?,
        KanbanWebViewAction::ToggleRepoScope
    );
    assert_eq!(
        KanbanWebViewAction::from_built_in_action("refresh", &JsonValue::Null)?,
        KanbanWebViewAction::Refresh
    );
    assert_eq!(
        KanbanWebViewAction::from_built_in_action("close_detail", &JsonValue::Null)?,
        KanbanWebViewAction::CloseDetail
    );

    let mut select_payload = BTreeMap::new();
    select_payload.insert(
        "ticket_id".into(),
        JsonValue::String("OwO-Workshop/owo-mux#434".into()),
    );
    assert_eq!(
        KanbanWebViewAction::from_built_in_action(
            "select_ticket",
            &JsonValue::Object(select_payload.clone()),
        )?,
        KanbanWebViewAction::SelectTicket {
            ticket_id: TicketId::new("OwO-Workshop/owo-mux#434"),
        }
    );
    assert_eq!(
        KanbanWebViewAction::from_built_in_action(
            "dispatch_ticket",
            &JsonValue::Object(select_payload),
        )?,
        KanbanWebViewAction::DispatchTicket {
            ticket_id: TicketId::new("OwO-Workshop/owo-mux#434"),
        }
    );

    let mut url_payload = BTreeMap::new();
    url_payload.insert(
        "url".into(),
        JsonValue::String("https://github.com/OwO-Workshop/owo-mux/issues/434".into()),
    );
    assert_eq!(
        KanbanWebViewAction::from_built_in_action(
            "open_external_url",
            &JsonValue::Object(url_payload),
        )?,
        KanbanWebViewAction::OpenExternalUrl {
            url: "https://github.com/OwO-Workshop/owo-mux/issues/434".into(),
        }
    );

    let mut unsafe_url = BTreeMap::new();
    unsafe_url.insert("url".into(), JsonValue::String("javascript:alert(1)".into()));
    assert!(
        KanbanWebViewAction::from_built_in_action(
            "open_external_url",
            &JsonValue::Object(unsafe_url),
        )
        .is_err()
    );
    assert!(KanbanWebViewAction::from_built_in_action("select_ticket", &JsonValue::Null).is_err());
    assert!(KanbanWebViewAction::from_built_in_action("unknown_action", &JsonValue::Null).is_err());
    Ok(())
}

#[test]
fn build_kanban_webview_snapshot_projects_four_columns_sync_and_selected_detail()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::HashMap;

    use owo_mux_core::{
        CockpitController, Host, HostId, KanbanSnapshotInput, MuxBuiltInSurface, RepoSlug,
        SessionStatus, ThemeColors, ThemePreset, TicketFilter, TicketRecord, TicketSyncPhase,
        TicketsStatusBarInput, build_kanban_webview_snapshot, project_kanban_columns,
        project_tickets_status_bar, render_built_in_surface_html,
    };

    let repo = RepoSlug::parse("OwO-Workshop/owo-mux")?;
    let local_id = HostId::new("local");
    let mut controller = CockpitController::new(Host::local(local_id.clone(), "mac-mini"));
    let active_sid = controller.create_session(&local_id, "Worker #10".into(), None)?;
    let attention_sid = controller.create_session(&local_id, "Needs Help #11".into(), None)?;
    controller.set_session_status(attention_sid, SessionStatus::NeedsAttention)?;

    let make_ticket = |num: u64, title: &str, labels: &[&str], url: &str, body: &str| {
        let id = repo.ticket_id(num);
        TicketRecord {
            id,
            repository: repo.clone(),
            number: num,
            title: title.into(),
            url: url.into(),
            body: body.into(),
            labels: labels.iter().map(|s| (*s).to_string()).collect(),
            assignees: vec!["constdecimalserrno".into()],
            is_open: true,
            parent_number: None,
            sub_issue_total: 2,
            sub_issue_completed: 1,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: Some("2026-12-05T00:00:00Z".into()),
            author: Some("constdecimalserrno".into()),
            comment_count: 3,
        }
    };

    let t_frontier = make_ticket(
        10,
        "Frontier item",
        &["ready-for-agent"],
        "https://github.com/OwO-Workshop/owo-mux/issues/10",
        "Frontier body",
    );
    let t_active = make_ticket(
        11,
        "Active item",
        &["runbook:03-implement"],
        "javascript:evil()",
        "## Rollout\n- [x] 1. Plan\n- [x] 2. Workspace\n- [ ] 3. Implement",
    );
    let t_needs_human = make_ticket(
        12,
        "Needs human item",
        &["ready-for-human"],
        "https://github.com/OwO-Workshop/owo-mux/issues/12",
        "Human review needed",
    );
    let mut t_blocked = make_ticket(
        13,
        "Blocked item",
        &["ready-for-agent"],
        "https://github.com/OwO-Workshop/owo-mux/issues/13",
        "Blocked on #10",
    );
    t_blocked.open_blocker_count = 1;
    t_blocked.blocked_by_numbers = vec![10];

    let records = vec![t_frontier, t_active.clone(), t_needs_human, t_blocked];
    let mut linked = HashMap::new();
    linked.insert(t_active.id.clone(), active_sid);
    let mut statuses = HashMap::new();
    statuses.insert(active_sid, SessionStatus::Running);
    statuses.insert(attention_sid, SessionStatus::NeedsAttention);

    let columns = project_kanban_columns(
        &records,
        &linked,
        &statuses,
        TicketFilter::CurrentRepo,
        Some(&repo),
    );
    let status_bar = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &TicketSyncPhase::Idle,
        last_synced_at_ms: Some(1_000),
        now_ms: 2_000,
        status_error: None,
        filter: TicketFilter::CurrentRepo,
        current_repo: Some(&repo),
        watched_repo_count: 1,
    });

    let snapshot = build_kanban_webview_snapshot(&KanbanSnapshotInput {
        theme: "midnight",
        columns: &columns,
        records: &records,
        sessions: controller.sessions(),
        linked_sessions: &linked,
        filter: TicketFilter::CurrentRepo,
        current_repo: Some(&repo),
        watched_repo_count: 1,
        status_bar: &status_bar,
        loading: false,
        status_error: None,
        config_error: None,
        dispatch_notice: None,
        selected_ticket_id: Some(&t_active.id),
    });

    assert_eq!(snapshot.get("surface").and_then(|v| v.as_str()), Some("kanban"));
    assert_eq!(snapshot.get("scope").and_then(|v| v.as_str()), Some("current_repo"));
    let cols = snapshot
        .get("columns")
        .and_then(|v| v.as_object())
        .ok_or("missing columns object")?;
    assert_eq!(cols.get("frontier").and_then(|v| v.as_array()).map(<[_]>::len), Some(1));
    assert_eq!(cols.get("active").and_then(|v| v.as_array()).map(<[_]>::len), Some(1));
    assert_eq!(cols.get("needs_human").and_then(|v| v.as_array()).map(<[_]>::len), Some(1));
    assert_eq!(cols.get("blocked").and_then(|v| v.as_array()).map(<[_]>::len), Some(1));

    let selected = snapshot
        .get("selected_ticket")
        .and_then(|v| v.as_object())
        .ok_or("missing selected_ticket")?;
    assert_eq!(selected.get("number").and_then(|v| v.as_u64()), Some(11));
    // Unsafe `javascript:` URL must be nulled out.
    assert_eq!(selected.get("url"), Some(&owo_mux_core::JsonValue::Null));
    assert_eq!(
        selected
            .get("linked_session")
            .and_then(|v| v.get("title"))
            .and_then(|v| v.as_str()),
        Some("Worker #10")
    );
    assert!(
        selected
            .get("runbook_steps")
            .and_then(|v| v.as_array())
            .is_some_and(|steps| steps.len() >= 3)
    );

    let html = render_built_in_surface_html(
        MuxBuiltInSurface::Kanban,
        ThemeColors::from_preset(ThemePreset::Midnight),
    );
    assert!(html.contains("Tickets Kanban"));
    assert!(html.contains("toggle_repo_scope"));
    assert!(html.contains("select_ticket"));
    assert!(html.contains("close_detail"));
    assert!(html.contains("dispatch_ticket"));
    assert!(html.contains("open_external_url"));
    assert!(html.contains("window.__owoMuxUpdate"));
    assert!(html.contains("window.ipc.postMessage"));
    assert!(!html.contains("innerHTML"));
    Ok(())
}

#[test]
fn ambient_webview_action_parses_valid_actions_and_rejects_invalid_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;

    use owo_mux_core::{AmbientPreset, AmbientWebViewAction, JsonValue};

    assert_eq!(
        AmbientWebViewAction::from_built_in_action("clear_preview", &JsonValue::Null)?,
        AmbientWebViewAction::ClearPreview
    );
    assert_eq!(
        AmbientWebViewAction::from_built_in_action("toggle_visible", &JsonValue::Null)?,
        AmbientWebViewAction::ToggleVisible
    );

    let mut preset_payload = BTreeMap::new();
    preset_payload.insert(
        "preset".into(),
        JsonValue::String("constellation_telemetry".into()),
    );
    let preset_obj = JsonValue::Object(preset_payload);
    assert_eq!(
        AmbientWebViewAction::from_built_in_action("preview_preset", &preset_obj)?,
        AmbientWebViewAction::PreviewPreset {
            preset: AmbientPreset::ConstellationTelemetry,
        }
    );
    assert_eq!(
        AmbientWebViewAction::from_built_in_action("select_preset", &preset_obj)?,
        AmbientWebViewAction::SelectPreset {
            preset: AmbientPreset::ConstellationTelemetry,
        }
    );

    let mut legacy_payload = BTreeMap::new();
    legacy_payload.insert("preset".into(), JsonValue::String("game_of_life".into()));
    assert_eq!(
        AmbientWebViewAction::from_built_in_action(
            "select_preset",
            &JsonValue::Object(legacy_payload)
        )?,
        AmbientWebViewAction::SelectPreset {
            preset: AmbientPreset::ConstellationTelemetry,
        }
    );

    let mut custom_payload = BTreeMap::new();
    custom_payload.insert("id".into(), JsonValue::String("sunset_tide".into()));
    let custom_obj = JsonValue::Object(custom_payload);
    assert_eq!(
        AmbientWebViewAction::from_built_in_action("preview_custom", &custom_obj)?,
        AmbientWebViewAction::PreviewCustom {
            id: "sunset_tide".into(),
        }
    );
    assert_eq!(
        AmbientWebViewAction::from_built_in_action("select_custom", &custom_obj)?,
        AmbientWebViewAction::SelectCustom {
            id: "sunset_tide".into(),
        }
    );
    assert_eq!(
        AmbientWebViewAction::from_built_in_action("delete_custom", &custom_obj)?,
        AmbientWebViewAction::DeleteCustom {
            id: "sunset_tide".into(),
        }
    );

    let mut bad_preset = BTreeMap::new();
    bad_preset.insert("preset".into(), JsonValue::String("not_a_preset".into()));
    assert!(
        AmbientWebViewAction::from_built_in_action("select_preset", &JsonValue::Object(bad_preset))
            .is_err()
    );
    let mut empty_id = BTreeMap::new();
    empty_id.insert("id".into(), JsonValue::String("   ".into()));
    assert!(
        AmbientWebViewAction::from_built_in_action("delete_custom", &JsonValue::Object(empty_id))
            .is_err()
    );
    assert!(
        AmbientWebViewAction::from_built_in_action("preview_preset", &JsonValue::Null).is_err()
    );
    assert!(
        AmbientWebViewAction::from_built_in_action("unknown_action", &JsonValue::Null).is_err()
    );
    Ok(())
}

#[test]
fn build_ambient_webview_snapshot_projects_categories_presets_and_custom_ambients()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{
        AmbientCategory, AmbientPreset, AmbientSnapshotInput, CustomAmbientSummary,
        MuxBuiltInSurface, ThemeColors, ThemePreset, build_ambient_webview_snapshot,
        render_built_in_surface_html,
    };

    let custom = vec![
        CustomAmbientSummary {
            id: "sunset_tide",
            label: "Sunset Tide",
        },
        CustomAmbientSummary {
            id: "neon_rain",
            label: "Neon Rain",
        },
    ];
    let snapshot = build_ambient_webview_snapshot(&AmbientSnapshotInput {
        theme: "midnight",
        visible: true,
        active_preset: AmbientPreset::ArchitecturalHorizon,
        active_custom_id: Some("sunset_tide"),
        custom_ambients: &custom,
    });

    assert_eq!(
        snapshot.get("surface").and_then(|v| v.as_str()),
        Some("ambient")
    );
    assert_eq!(snapshot.get("theme").and_then(|v| v.as_str()), Some("midnight"));
    assert_eq!(snapshot.get("visible").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        snapshot.get("active_preset").and_then(|v| v.as_str()),
        Some("architectural_horizon")
    );
    assert_eq!(
        snapshot.get("active_custom_id").and_then(|v| v.as_str()),
        Some("sunset_tide")
    );

    let categories = snapshot
        .get("categories")
        .and_then(|v| v.as_array())
        .ok_or("missing categories array")?;
    assert_eq!(categories.len(), AmbientCategory::ALL.len());
    let category_slugs: Vec<&str> = categories
        .iter()
        .filter_map(|c| c.get("slug").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(category_slugs, vec!["vector"]);

    let presets = snapshot
        .get("presets")
        .and_then(|v| v.as_array())
        .ok_or("missing presets array")?;
    assert_eq!(presets.len(), 6);
    assert_eq!(presets.len(), AmbientPreset::ALL.len());
    for preset in presets {
        assert!(
            preset
                .get("description")
                .and_then(|v| v.as_str())
                .is_some_and(|d| !d.is_empty()),
            "expected non-empty description for ambient preset"
        );
    }
    for category in AmbientCategory::ALL {
        let count = presets
            .iter()
            .filter(|p| p.get("category").and_then(|v| v.as_str()) == Some(category.slug()))
            .count();
        assert_eq!(count, 6, "expected 6 presets in category {}", category.slug());
    }

    let custom_out = snapshot
        .get("custom_ambients")
        .and_then(|v| v.as_array())
        .ok_or("missing custom_ambients array")?;
    assert_eq!(custom_out.len(), 2);
    assert_eq!(
        custom_out[0].get("id").and_then(|v| v.as_str()),
        Some("sunset_tide")
    );
    assert_eq!(
        custom_out[0].get("label").and_then(|v| v.as_str()),
        Some("Sunset Tide")
    );

    let html = render_built_in_surface_html(
        MuxBuiltInSurface::Ambient,
        ThemeColors::from_preset(ThemePreset::Midnight),
    );
    assert!(html.contains("data-owo-surface=\"ambient\""));
    assert!(html.contains("preview_preset"));
    assert!(html.contains("preview_custom"));
    assert!(html.contains("clear_preview"));
    assert!(html.contains("select_preset"));
    assert!(html.contains("select_custom"));
    assert!(html.contains("toggle_visible"));
    assert!(html.contains("delete_custom"));
    assert!(html.contains("window.__owoMuxUpdate"));
    assert!(html.contains("window.ipc.postMessage"));
    assert!(!html.contains("innerHTML"));
    Ok(())
}

#[test]
fn ambient_webview_css_keeps_badge_pills_single_line_and_non_shrinking()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{
        MuxBuiltInSurface, ThemeColors, ThemePreset, render_built_in_surface_html,
    };

    fn css_rule_body<'a>(html: &'a str, selector: &str) -> Result<&'a str, String> {
        let marker = format!("{selector} {{");
        let start = html
            .find(&marker)
            .ok_or_else(|| format!("missing CSS rule `{selector}`"))?
            + marker.len();
        let rest = &html[start..];
        let end = rest
            .find('}')
            .ok_or_else(|| format!("unterminated CSS rule `{selector}`"))?;
        Ok(&rest[..end])
    }

    let theme = ThemeColors::from_preset(ThemePreset::Midnight);
    let ambient_html = render_built_in_surface_html(MuxBuiltInSurface::Ambient, theme);

    let badge_rule = css_rule_body(&ambient_html, ".badge")?;
    assert!(
        badge_rule.contains("white-space: nowrap;"),
        "expected ambient .badge to set white-space: nowrap; got:\n{badge_rule}"
    );
    assert!(
        badge_rule.contains("flex-shrink: 0;"),
        "expected ambient .badge to set flex-shrink: 0; got:\n{badge_rule}"
    );
    assert!(
        badge_rule.contains("line-height: 1.2;"),
        "expected ambient .badge to set line-height: 1.2; got:\n{badge_rule}"
    );

    let card_top_rule = css_rule_body(&ambient_html, ".card-top")?;
    assert!(
        card_top_rule.contains("align-items: flex-start;"),
        "expected ambient .card-top to align-items: flex-start; got:\n{card_top_rule}"
    );

    let card_title_rule = css_rule_body(&ambient_html, ".card-title")?;
    assert!(
        card_title_rule.contains("min-width: 0;"),
        "expected ambient .card-title to set min-width: 0; got:\n{card_title_rule}"
    );

    let sessions_html = render_built_in_surface_html(MuxBuiltInSurface::SessionTracker, theme);
    let sessions_badge_rule = css_rule_body(&sessions_html, ".badge")?;
    assert!(
        sessions_badge_rule.contains("white-space: nowrap;"),
        "expected sessions .badge to set white-space: nowrap; got:\n{sessions_badge_rule}"
    );
    assert!(
        sessions_badge_rule.contains("flex-shrink: 0;"),
        "expected sessions .badge to set flex-shrink: 0; got:\n{sessions_badge_rule}"
    );
    Ok(())
}

#[test]
fn session_tracker_webview_action_parses_all_supported_actions_and_rejects_invalid_payloads()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;

    use owo_mux_core::{HostId, JsonValue, SessionTrackerWebViewAction};

    let mut attach_payload = BTreeMap::new();
    attach_payload.insert("host_id".into(), JsonValue::String("devbox".into()));
    attach_payload.insert("tmux_pane_id".into(), JsonValue::String("%5".into()));
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "attach_unattached_pane",
            &JsonValue::Object(attach_payload),
        )?,
        SessionTrackerWebViewAction::AttachUnattachedPane {
            host_id: HostId::new("devbox"),
            tmux_pane_id: "%5".into(),
        }
    );

    let mut history_key = BTreeMap::new();
    history_key.insert("host_id".into(), JsonValue::String("local".into()));
    history_key.insert("title".into(), JsonValue::String("Docs site".into()));
    history_key.insert("closed_at_ms".into(), JsonValue::Integer(4_000));
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "reopen_history",
            &JsonValue::Object(history_key.clone()),
        )?,
        SessionTrackerWebViewAction::ReopenHistory {
            host_id: HostId::new("local"),
            title: "Docs site".into(),
            closed_at_ms: 4_000,
        }
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "delete_history",
            &JsonValue::Object(history_key),
        )?,
        SessionTrackerWebViewAction::DeleteHistory {
            host_id: HostId::new("local"),
            title: "Docs site".into(),
            closed_at_ms: 4_000,
        }
    );

    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action("clear_history", &JsonValue::Null)?,
        SessionTrackerWebViewAction::ClearHistory
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "clear_all_sessions",
            &JsonValue::Null,
        )?,
        SessionTrackerWebViewAction::ClearAllSessions
    );

    let mut launch_ws = BTreeMap::new();
    launch_ws.insert("slug".into(), JsonValue::String("owo-work".into()));
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "launch_workspace_preset",
            &JsonValue::Object(launch_ws.clone()),
        )?,
        SessionTrackerWebViewAction::LaunchWorkspacePreset {
            slug: "owo-work".into(),
        }
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "delete_workspace_preset",
            &JsonValue::Object(launch_ws),
        )?,
        SessionTrackerWebViewAction::DeleteWorkspacePreset {
            slug: "owo-work".into(),
        }
    );

    let mut save_ws = BTreeMap::new();
    save_ws.insert("slug".into(), JsonValue::String("owo-work".into()));
    save_ws.insert("label".into(), JsonValue::String("  OwO Work  ".into()));
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "save_workspace_preset",
            &JsonValue::Object(save_ws),
        )?,
        SessionTrackerWebViewAction::SaveWorkspacePreset {
            slug: "owo-work".into(),
            label: Some("OwO Work".into()),
        }
    );

    let mut save_ws_no_label = BTreeMap::new();
    save_ws_no_label.insert("slug".into(), JsonValue::String("default".into()));
    save_ws_no_label.insert("label".into(), JsonValue::Null);
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "save_workspace_preset",
            &JsonValue::Object(save_ws_no_label),
        )?,
        SessionTrackerWebViewAction::SaveWorkspacePreset {
            slug: "default".into(),
            label: None,
        }
    );

    let mut bad_ws = BTreeMap::new();
    bad_ws.insert("slug".into(), JsonValue::String("../escape".into()));
    assert!(
        SessionTrackerWebViewAction::from_built_in_action(
            "launch_workspace_preset",
            &JsonValue::Object(bad_ws.clone()),
        )
        .is_err()
    );
    assert!(
        SessionTrackerWebViewAction::from_built_in_action(
            "delete_workspace_preset",
            &JsonValue::Object(bad_ws.clone()),
        )
        .is_err()
    );
    assert!(
        SessionTrackerWebViewAction::from_built_in_action(
            "save_workspace_preset",
            &JsonValue::Object(bad_ws),
        )
        .is_err()
    );

    // Invalid payloads fail closed.
    let mut bad_attach = BTreeMap::new();
    bad_attach.insert("host_id".into(), JsonValue::String("devbox".into()));
    bad_attach.insert("tmux_pane_id".into(), JsonValue::String("   ".into()));
    assert!(
        SessionTrackerWebViewAction::from_built_in_action(
            "attach_unattached_pane",
            &JsonValue::Object(bad_attach),
        )
        .is_err()
    );
    let mut neg_ts = BTreeMap::new();
    neg_ts.insert("host_id".into(), JsonValue::String("local".into()));
    neg_ts.insert("title".into(), JsonValue::String("Docs site".into()));
    neg_ts.insert("closed_at_ms".into(), JsonValue::Integer(-1));
    assert!(
        SessionTrackerWebViewAction::from_built_in_action(
            "reopen_history",
            &JsonValue::Object(neg_ts.clone()),
        )
        .is_err()
    );
    assert!(
        SessionTrackerWebViewAction::from_built_in_action(
            "delete_history",
            &JsonValue::Object(neg_ts),
        )
        .is_err()
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "create_folder",
            &JsonValue::Object(BTreeMap::from([(
                "name".into(),
                JsonValue::String("OwO-Workshop".into()),
            )])),
        )?,
        SessionTrackerWebViewAction::CreateFolder {
            name: "OwO-Workshop".into(),
        }
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "delete_folder",
            &JsonValue::Object(BTreeMap::from([(
                "folder_id".into(),
                JsonValue::String("folder-1".into()),
            )])),
        )?,
        SessionTrackerWebViewAction::DeleteFolder {
            folder_id: "folder-1".into(),
        }
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "reorder_folder",
            &JsonValue::Object(BTreeMap::from([
                ("folder_id".into(), JsonValue::String("folder-2".into())),
                ("target_index".into(), JsonValue::Integer(0)),
            ])),
        )?,
        SessionTrackerWebViewAction::ReorderFolder {
            folder_id: "folder-2".into(),
            target_index: 0,
        }
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "set_new_session_command",
            &JsonValue::Object(BTreeMap::from([(
                "command".into(),
                JsonValue::String("  claude --resume  ".into()),
            )])),
        )?,
        SessionTrackerWebViewAction::SetNewSessionCommand {
            command: Some("claude --resume".into()),
        }
    );
    assert_eq!(
        SessionTrackerWebViewAction::from_built_in_action(
            "set_new_session_command",
            &JsonValue::Object(BTreeMap::from([("command".into(), JsonValue::Null)])),
        )?,
        SessionTrackerWebViewAction::SetNewSessionCommand { command: None }
    );
    assert!(
        SessionTrackerWebViewAction::from_built_in_action("unknown_action", &JsonValue::Null)
            .is_err()
    );
    Ok(())
}

#[test]
fn build_session_tracker_webview_snapshot_projects_active_unattached_and_history_records()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::HashMap;

    use owo_mux_core::{
        BuddySpecies, CockpitController, DetectedAgentKind, Host, HostId, MuxBuiltInSurface,
        SessionHistoryEntry, SessionTrackerSnapshotInput, ThemeColors, ThemePreset, TicketId,
        UnattachedPaneItem, WORKSPACE_PRESET_SCHEMA_VERSION, WorkspacePreset,
        WorkspacePresetSession, build_session_tracker_webview_snapshot,
        render_built_in_surface_html,
    };

    let local = HostId::new("local");
    let remote = HostId::new("devbox");
    let mut controller = CockpitController::new(Host::local(local.clone(), "Local"));
    let live_id =
        controller.create_session(&local, "API Server".into(), Some("/work/api".into()))?;
    controller.set_session_detected_agent(live_id, DetectedAgentKind::ClaudeCode)?;
    controller.set_session_agent_session_id(
        live_id,
        Some("11111111-2222-4333-8444-555555555555".into()),
    )?;
    let helper_id = controller.create_session(&local, "OwO Helper".into(), None)?;
    controller.set_session_helper(helper_id, true)?;
    let _tracker_id =
        controller.open_built_in_webview_session(&local, MuxBuiltInSurface::SessionTracker)?;

    let mut folder_names = HashMap::new();
    folder_names.insert("backend".into(), "Backend".into());

    let unattached = vec![UnattachedPaneItem {
        host_id: remote.clone(),
        tmux_pane_id: "%5".into(),
        tmux_window_id: "@2".into(),
        title: "Remote worker".into(),
        working_directory: Some("/srv/worker".into()),
        current_command: Some("cargo".into()),
    }];

    let history = vec![
        // Deduplicated against unattached pane %5 on devbox.
        SessionHistoryEntry {
            session_id: Some("s-5".into()),
            title: "Remote worker old".into(),
            host_id: remote.clone(),
            working_directory: Some("/srv/worker".into()),
            tmux_pane_id: Some("%5".into()),
            buddy_species: Some(BuddySpecies::from_sequence(0)),
            buddy_icon: None,
            linked_ticket_id: None,
            agent_session_id: None,
            closed_at_ms: 9_000,
        },
        // Closed history entry that should appear with original history_index = 1.
        SessionHistoryEntry {
            session_id: Some("s-11".into()),
            title: "Docs site".into(),
            host_id: local.clone(),
            working_directory: Some("/work/docs".into()),
            tmux_pane_id: None,
            buddy_species: Some(BuddySpecies::from_sequence(0)),
            buddy_icon: None,
            linked_ticket_id: Some(TicketId::new("owo-workshop/owo-mux#436")),
            agent_session_id: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into()),
            closed_at_ms: 4_000,
        },
    ];

    let workspaces = vec![WorkspacePreset {
        slug: "owo-work".into(),
        schema_version: WORKSPACE_PRESET_SCHEMA_VERSION,
        label: "OwO Work".into(),
        include: vec!["base".into()],
        sessions: vec![
            WorkspacePresetSession {
                folder: Some("OwO".into()),
                title: "Mux".into(),
                host: "mini".into(),
                cwd: Some("/work/owo-mux".into()),
                agent: Some("claude".into()),
            },
            WorkspacePresetSession {
                folder: None,
                title: "Local".into(),
                host: "local".into(),
                cwd: None,
                agent: None,
            },
        ],
    }];

    let live_sessions_by_pane = HashMap::new();
    let snapshot = build_session_tracker_webview_snapshot(&SessionTrackerSnapshotInput {
        theme: "midnight",
        sessions: controller.sessions(),
        active_session_id: Some(live_id),
        folder_names: &folder_names,
        folders: controller.folders(),
        unattached_panes: &unattached,
        history_entries: &history,
        live_sessions_by_pane: &live_sessions_by_pane,
        workspaces: &workspaces,
        new_session_command: Some("claude"),
        now_epoch_ms: 124_000,
    });

    assert_eq!(
        snapshot
            .get("new_session_command")
            .and_then(|v| v.as_str()),
        Some("claude")
    );
    let folders_out = snapshot
        .get("folders")
        .and_then(|v| v.as_array())
        .ok_or("missing folders")?;
    assert_eq!(folders_out.len(), controller.folders().len());

    let workspaces_out = snapshot
        .get("workspaces")
        .and_then(|v| v.as_array())
        .ok_or("missing workspaces")?;
    assert_eq!(workspaces_out.len(), 1);
    assert_eq!(
        workspaces_out[0].get("slug").and_then(|v| v.as_str()),
        Some("owo-work")
    );
    assert_eq!(
        workspaces_out[0].get("label").and_then(|v| v.as_str()),
        Some("OwO Work")
    );
    assert_eq!(
        workspaces_out[0]
            .get("session_count")
            .and_then(|v| v.as_i64()),
        Some(2)
    );
    assert_eq!(
        workspaces_out[0]
            .get("include_count")
            .and_then(|v| v.as_i64()),
        Some(1)
    );
    let ws_hosts = workspaces_out[0]
        .get("hosts")
        .and_then(|v| v.as_array())
        .ok_or("missing workspace hosts")?;
    let host_strs: Vec<&str> = ws_hosts.iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(host_strs, vec!["local", "mini"]);

    assert_eq!(
        snapshot.get("surface").and_then(|v| v.as_str()),
        Some("session-tracker")
    );
    assert_eq!(
        snapshot.get("theme").and_then(|v| v.as_str()),
        Some("midnight")
    );

    // Active sessions excludes the SessionTracker built-in WebView itself and hidden OwO Helper sessions.
    let active = snapshot
        .get("active_sessions")
        .and_then(|v| v.as_array())
        .ok_or("missing active_sessions")?;
    assert_eq!(active.len(), 1);
    assert_eq!(
        active[0].get("title").and_then(|v| v.as_str()),
        Some("API Server")
    );
    assert_eq!(
        active[0].get("agent").and_then(|v| v.as_str()),
        Some("Claude")
    );
    assert_eq!(
        active[0].get("agent_session_id").and_then(|v| v.as_str()),
        Some("11111111-2222-4333-8444-555555555555")
    );
    assert_eq!(
        active[0].get("is_active").and_then(|v| v.as_bool()),
        Some(true)
    );

    let unattached_out = snapshot
        .get("unattached_panes")
        .and_then(|v| v.as_array())
        .ok_or("missing unattached_panes")?;
    assert_eq!(unattached_out.len(), 1);
    assert_eq!(
        unattached_out[0].get("action").and_then(|v| v.as_str()),
        Some("attach")
    );
    assert_eq!(
        unattached_out[0]
            .get("tmux_pane_id")
            .and_then(|v| v.as_str()),
        Some("%5")
    );

    let history_out = snapshot
        .get("history_entries")
        .and_then(|v| v.as_array())
        .ok_or("missing history_entries")?;
    assert_eq!(history_out.len(), 1);
    assert_eq!(
        history_out[0].get("closed_at_ms").and_then(|v| v.as_i64()),
        Some(4_000)
    );
    assert_eq!(
        history_out[0].get("title").and_then(|v| v.as_str()),
        Some("Docs site")
    );
    assert_eq!(
        history_out[0].get("action").and_then(|v| v.as_str()),
        Some("reopen")
    );
    assert_eq!(
        history_out[0].get("closed_age").and_then(|v| v.as_str()),
        Some("2m ago")
    );
    assert_eq!(
        history_out[0]
            .get("agent_session_id")
            .and_then(|v| v.as_str()),
        Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")
    );

    let html = render_built_in_surface_html(
        MuxBuiltInSurface::SessionTracker,
        ThemeColors::from_preset(ThemePreset::Midnight),
    );
    assert!(html.contains("data-owo-surface=\"session-tracker\""));
    assert!(html.contains("focus_session"));
    assert!(html.contains("attach_unattached_pane"));
    assert!(html.contains("reopen_history"));
    assert!(html.contains("delete_history"));
    assert!(html.contains("clear_history"));
    assert!(html.contains("clear-all-sessions-btn"));
    assert!(html.contains("clear_all_sessions"));
    assert!(html.contains("Clear All Sessions"));
    assert!(html.contains("Hold to Clear All Sessions"));
    assert!(!html.contains("Confirm Clear All?"));
    assert!(html.contains("HOLD_CONFIRM_MS"));
    assert!(html.contains("attachHoldAction"));
    assert!(html.contains("--hold-progress"));
    assert!(html.contains("pointerdown"));
    assert!(html.contains("pointerup"));
    assert!(html.contains("pointerleave"));
    assert!(html.contains("pointercancel"));
    assert!(html.contains("launch_workspace_preset"));
    assert!(html.contains("save_workspace_preset"));
    assert!(html.contains("delete_workspace_preset"));
    assert!(html.contains("Save Current Workspace"));
    assert!(html.contains("agent_session_id"));
    assert!(html.contains("session-id"));
    assert!(html.contains("Copy ID"));
    assert!(html.contains("window.__owoMuxUpdate"));
    assert!(html.contains("window.ipc.postMessage"));
    assert!(!html.contains("innerHTML"));
    Ok(())
}

#[test]
fn system_monitor_webview_action_parses_valid_actions_and_rejects_invalid_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;

    use owo_mux_core::{HostId, JsonValue, SystemMonitorWebViewAction};

    assert_eq!(
        SystemMonitorWebViewAction::from_built_in_action("refresh", &JsonValue::Null)?,
        SystemMonitorWebViewAction::Refresh
    );
    assert_eq!(
        SystemMonitorWebViewAction::from_built_in_action("toggle_keep_alive", &JsonValue::Null)?,
        SystemMonitorWebViewAction::ToggleKeepAlive
    );

    let mut select_payload = BTreeMap::new();
    select_payload.insert("host_id".into(), JsonValue::String("devbox".into()));
    assert_eq!(
        SystemMonitorWebViewAction::from_built_in_action(
            "select_host",
            &JsonValue::Object(select_payload),
        )?,
        SystemMonitorWebViewAction::SelectHost {
            host_id: HostId::new("devbox"),
        }
    );

    let mut blank_host = BTreeMap::new();
    blank_host.insert("host_id".into(), JsonValue::String("   ".into()));
    assert!(
        SystemMonitorWebViewAction::from_built_in_action(
            "select_host",
            &JsonValue::Object(blank_host),
        )
        .is_err()
    );
    assert!(
        SystemMonitorWebViewAction::from_built_in_action("select_host", &JsonValue::Null).is_err()
    );
    assert!(
        SystemMonitorWebViewAction::from_built_in_action("unknown_action", &JsonValue::Null)
            .is_err()
    );
    Ok(())
}

#[test]
fn build_system_monitor_webview_snapshot_projects_telemetry_hosts_keep_alive_and_sessions()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{
        AgentUsageMetrics, CockpitController, CpuMetrics, Host, HostConnectionStatus, HostId,
        MemoryMetrics, MuxBuiltInSurface, ProcessMemoryEntry, SessionStatus, StorageVolume,
        SystemMetricsSnapshot, SystemMonitorHostSummary, SystemMonitorSnapshotInput, ThemeColors,
        ThemePreset, UsageCacheState, build_system_monitor_webview_snapshot,
        render_built_in_surface_html,
    };

    let local_id = HostId::new("local");
    let remote_id = HostId::new("txbot-1");
    let mut controller = CockpitController::new(Host::local(local_id.clone(), "mac-mini"));
    controller.register_host(Host::remote_ssh(
        remote_id.clone(),
        "txbot-1",
        "txbot-1",
    ))?;
    let local_sid = controller.create_session(&local_id, "Build Agent".into(), None)?;
    controller.set_session_status(local_sid, SessionStatus::Running)?;
    let _remote_sid = controller.create_session(&remote_id, "Remote Monitor".into(), None)?;
    let (_sysmon_sid, _) =
        controller.open_built_in_webview_session(&local_id, MuxBuiltInSurface::SystemMonitor)?;

    let metrics = SystemMetricsSnapshot {
        host_id: local_id.clone(),
        collected_at_epoch_secs: 2_000,
        cpu: CpuMetrics {
            global_percent: 42.5,
            per_core_percent: vec![20.0, 65.0, 90.0],
        },
        memory: MemoryMetrics {
            ram_used_bytes: 16 * 1024 * 1024 * 1024,
            ram_total_bytes: 32 * 1024 * 1024 * 1024,
            swap_used_bytes: 1024 * 1024 * 1024,
            swap_total_bytes: 4 * 1024 * 1024 * 1024,
        },
        top_processes: vec![ProcessMemoryEntry {
            name: "rust-analyzer".into(),
            rss_bytes: 4 * 1024 * 1024 * 1024,
        }],
        storage: vec![StorageVolume {
            mount_point: "/Volumes/Tabletop".into(),
            used_bytes: 900 * 1024 * 1024 * 1024,
            total_bytes: 1_800 * 1024 * 1024 * 1024,
        }],
        agent_usage: UsageCacheState::Available(AgentUsageMetrics {
            epoch_secs: 1_900,
            five_hour_percent: 38.0,
            five_hour_reset: "2h10m".into(),
            seven_day_percent: 55.0,
            seven_day_reset: "4d".into(),
            pace_percent: 12,
            five_hour_disabled: false,
            five_hour_unavailable: false,
        }),
        raw_cpu_ticks: None,
    };
    let mut keep_alive_ctrl = owo_mux_core::KeepAliveController::new(
        owo_mux_core::SimPowerAssertion::new(owo_mux_core::PowerEnvironment::default()),
    );
    keep_alive_ctrl.enable()?;
    let keep_alive = keep_alive_ctrl.summary(controller.hosts(), controller.sessions());

    let host_summaries = vec![
        SystemMonitorHostSummary {
            id: local_id.clone(),
            label: "mac-mini".into(),
            connection_status: HostConnectionStatus::Local,
        },
        SystemMonitorHostSummary {
            id: remote_id.clone(),
            label: "txbot-1".into(),
            connection_status: HostConnectionStatus::Connected,
        },
    ];

    let snapshot = build_system_monitor_webview_snapshot(&SystemMonitorSnapshotInput {
        theme: "midnight",
        selected_host_id: &local_id,
        hosts: &host_summaries,
        snapshot: Some(&metrics),
        error: None,
        loading: false,
        keep_alive_summary: &keep_alive,
        keep_alive_awake_secs: Some(3_660),
        sessions: controller.sessions(),
    });

    assert_eq!(
        snapshot.get("surface").and_then(|v| v.as_str()),
        Some("system-monitor")
    );
    assert_eq!(
        snapshot.get("selected_host_id").and_then(|v| v.as_str()),
        Some("local")
    );
    assert_eq!(
        snapshot
            .get("hosts")
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(2)
    );
    assert_eq!(
        snapshot
            .get("keep_alive")
            .and_then(|v| v.get("enabled"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        snapshot
            .get("metrics")
            .and_then(|v| v.get("cpu"))
            .and_then(|v| v.get("core_count"))
            .and_then(|v| v.as_u64()),
        Some(3)
    );
    assert_eq!(
        snapshot
            .get("metrics")
            .and_then(|v| v.get("top_processes"))
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(1)
    );
    assert_eq!(
        snapshot
            .get("metrics")
            .and_then(|v| v.get("storage"))
            .and_then(|v| v.as_array())
            .map(<[_]>::len),
        Some(1)
    );
    assert_eq!(
        snapshot
            .get("metrics")
            .and_then(|v| v.get("agent_usage"))
            .and_then(|v| v.get("state"))
            .and_then(|v| v.as_str()),
        Some("available")
    );
    // Only non-SystemMonitor sessions on the selected host (`local`) appear in the host sessions list.
    let host_sessions = snapshot
        .get("sessions")
        .and_then(|v| v.as_array())
        .ok_or("missing sessions array")?;
    assert_eq!(host_sessions.len(), 1);
    assert_eq!(
        host_sessions[0].get("title").and_then(|v| v.as_str()),
        Some("Build Agent")
    );

    let html = render_built_in_surface_html(
        MuxBuiltInSurface::SystemMonitor,
        ThemeColors::from_preset(ThemePreset::Midnight),
    );
    assert!(html.contains("System Monitor"));
    assert!(html.contains("select_host"));
    assert!(html.contains("toggle_keep_alive"));
    assert!(html.contains("focus_session"));
    assert!(html.contains("window.__owoMuxUpdate"));
    assert!(html.contains("window.ipc.postMessage"));
    assert!(!html.contains("innerHTML"));
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn owo_ui_peer_auth_extracts_local_peertoken_and_rejects_mismatched_tokens()
-> Result<(), Box<dyn std::error::Error>> {
    use owo_mux_core::{
        AUDIT_TOKEN_EUID_INDEX, AUDIT_TOKEN_PID_INDEX, PeerCodeSigningIdentity,
        inspect_peer_code_signing_by_audit_token, validate_audit_token_fields,
        validate_peer_code_signing, verify_peer_credentials, verify_peer_credentials_raw_fd,
    };
    use std::os::unix::net::UnixStream;

    let (stream_a, _stream_b) = UnixStream::pair()?;
    let creds = verify_peer_credentials(&stream_a)?;
    assert_eq!(creds.audit_token[AUDIT_TOKEN_EUID_INDEX], creds.uid);
    assert_eq!(creds.audit_token[AUDIT_TOKEN_PID_INDEX], std::process::id());
    assert!(creds.code_signing.is_valid);

    assert!(validate_audit_token_fields(&[0; 8], creds.uid, creds.pid).is_err());
    assert!(
        validate_audit_token_fields(&creds.audit_token, creds.uid.wrapping_add(1), creds.pid)
            .is_err()
    );
    assert!(verify_peer_credentials_raw_fd(-1).is_err());
    assert!(inspect_peer_code_signing_by_audit_token(&[0xDEAD_BEEF; 8]).is_err());

    let signed_mux = PeerCodeSigningIdentity {
        signing_identifier: Some("dev.constdecimalserrno.owo-mux".into()),
        team_identifier: Some("TEAMOWO123".into()),
        is_adhoc: false,
        is_valid: true,
    };
    let wrong_team_ui = PeerCodeSigningIdentity {
        signing_identifier: Some("com.rogue.ui".into()),
        team_identifier: Some("ROGUE99999".into()),
        is_adhoc: false,
        is_valid: true,
    };
    assert!(validate_peer_code_signing(&signed_mux, &wrong_team_ui).is_err());
    Ok(())
}

#[test]
fn parse_owo_room_join_url_enforces_strict_host_query_and_secret_hygiene() -> Result<(), CoreError>
{
    use owo_mux_core::{
        OWO_ROOM_MAX_HOST_BYTES, OWO_ROOM_MAX_ID_BYTES, OWO_ROOM_MAX_KEY_BYTES,
        OWO_ROOM_MAX_URL_BYTES, RoomSecret, default_owo_room_socket_path_from,
        parse_owo_room_join_url,
    };

    let valid = parse_owo_room_join_url(
        "owo://room/join?host=room-relay.owo.dev&id=room_01-XYZ&k=secretKey_1234=",
    )?;
    assert_eq!(valid.host, "room-relay.owo.dev");
    assert_eq!(valid.room_id, "room_01-XYZ");
    assert_eq!(valid.key.expose(), "secretKey_1234=");
    assert_eq!(format!("{:?}", valid.key), "[REDACTED]");
    assert_eq!(format!("{}", valid.key), "[REDACTED]");
    assert!(!format!("{valid:?}").contains("secretKey_1234="));
    assert_eq!(
        valid.browser_fallback_url(),
        "https://room-relay.owo.dev/room/room_01-XYZ"
    );

    let reordered = parse_owo_room_join_url(
        "OWO://room/join?k=token99&id=r1&host=Sub.Example.COM",
    )?;
    assert_eq!(reordered.host, "sub.example.com");
    assert_eq!(reordered.room_id, "r1");
    assert_eq!(reordered.key, RoomSecret::new("token99".into()));

    let oversized_url = format!(
        "owo://room/join?host=relay.owo.dev&id=r1&k={}",
        "a".repeat(OWO_ROOM_MAX_URL_BYTES)
    );
    let oversized_host = format!(
        "owo://room/join?host={}.com&id=r1&k=abc",
        "a".repeat(OWO_ROOM_MAX_HOST_BYTES)
    );
    let oversized_id = format!(
        "owo://room/join?host=relay.owo.dev&id={}&k=abc",
        "r".repeat(OWO_ROOM_MAX_ID_BYTES + 1)
    );
    let oversized_key = format!(
        "owo://room/join?host=relay.owo.dev&id=r1&k={}",
        "k".repeat(OWO_ROOM_MAX_KEY_BYTES + 1)
    );

    let rejected = [
        "",
        "https://room/join?host=relay.owo.dev&id=r1&k=abc",
        "owo-ui://room/join?host=relay.owo.dev&id=r1&k=abc",
        "owo://room/join",
        "owo://room/join?",
        "owo://room/other?host=relay.owo.dev&id=r1&k=abc",
        "owo://room/join/extra?host=relay.owo.dev&id=r1&k=abc",
        "owo://room/../room/join?host=relay.owo.dev&id=r1&k=abc",
        "owo://user@room/join?host=relay.owo.dev&id=r1&k=abc",
        "owo://room/join?host=relay.owo.dev&id=r1",
        "owo://room/join?host=relay.owo.dev&k=abc",
        "owo://room/join?id=r1&k=abc",
        "owo://room/join?host=relay.owo.dev&id=r1&k=abc&extra=1",
        "owo://room/join?host=relay.owo.dev&host=other.dev&id=r1&k=abc",
        "owo://room/join?host=relay.owo.dev&id=r1&k=abc#frag",
        "owo://room/join?host=user@relay.owo.dev&id=r1&k=abc",
        "owo://room/join?host=https://relay.owo.dev&id=r1&k=abc",
        "owo://room/join?host=relay.owo.dev:443&id=r1&k=abc",
        "owo://room/join?host=127.0.0.1&id=r1&k=abc",
        "owo://room/join?host=192.168.1.10&id=r1&k=abc",
        "owo://room/join?host=[::1]&id=r1&k=abc",
        "owo://room/join?host=::1&id=r1&k=abc",
        "owo://room/join?host=2130706433&id=r1&k=abc",
        "owo://room/join?host=0x7f000001&id=r1&k=abc",
        "owo://room/join?host=-bad.owo.dev&id=r1&k=abc",
        "owo://room/join?host=bad-.owo.dev&id=r1&k=abc",
        "owo://room/join?host=bad_host.owo.dev&id=r1&k=abc",
        "owo://room/join?host=a..b.owo.dev&id=r1&k=abc",
        "owo://room/join?host=.owo.dev&id=r1&k=abc",
        "owo://room/join?host=owo.dev.&id=r1&k=abc",
        "owo://room/join?host=relay.owo.dev&id=../etc&k=abc",
        "owo://room/join?host=relay.owo.dev&id=a%2fb&k=abc",
        "owo://room/join?host=relay.owo.dev&id=a\\b&k=abc",
        "owo://room/join?host=relay.owo.dev&id=r1&k=abc\n",
        "owo://room/join?host=relay.owo.dev&id=r1&k=abc\0",
        "owo://room/join?host=relay.owo.dev&id=r1&k=a%00b",
        "owo://room/join?host=relay.owo.dev&id=r1&k=a%2eb",
        "owo://room/join?host=relay.owo.dev&id=r1&k=a/b",
        "owo://room/join?host=relay.owo.dev&id=r1&k=a b",
        oversized_url.as_str(),
        oversized_host.as_str(),
        oversized_id.as_str(),
        oversized_key.as_str(),
    ];
    for raw in rejected {
        assert!(
            parse_owo_room_join_url(raw).is_err(),
            "expected fail-closed rejection for `{raw}`"
        );
    }

    assert_eq!(
        default_owo_room_socket_path_from(Some(Path::new("/Users/tester"))),
        Some(PathBuf::from(
            "/Users/tester/Library/Application Support/owo/room/control.sock"
        ))
    );
    Ok(())
}

#[test]
fn session_tracker_destructive_controls_use_click_and_hold_with_clean_cancel() {
    use owo_mux_core::{MuxBuiltInSurface, ThemeColors, ThemePreset, render_built_in_surface_html};

    let html = render_built_in_surface_html(
        MuxBuiltInSurface::SessionTracker,
        ThemeColors::from_preset(ThemePreset::Midnight),
    );

    // Hold duration and CSS progress fill layer exist.
    assert!(html.contains("const HOLD_CONFIRM_MS = 850;"));
    assert!(html.contains("button.hold-action"));
    assert!(html.contains("width: var(--hold-progress);"));
    assert!(html.contains("button.hold-action.holding"));

    // Destructive header controls and row delete buttons are wired via attachHoldAction.
    assert!(html.contains("attachHoldAction(clearAllSessionsBtn"));
    assert!(html.contains("attachHoldAction(clearHistoryBtn"));
    assert!(html.contains("attachHoldAction(delBtn"));

    // Early release, pointer leave, pointer cancel, blur, and keyboard hold/cancel are handled.
    for required in [
        "pointerdown",
        "pointerup",
        "pointerleave",
        "pointercancel",
        "blur",
        "keydown",
        "keyup",
        "requestAnimationFrame",
        "cancelAnimationFrame",
        "visibilitychange",
    ] {
        assert!(
            html.contains(required),
            "expected Session Tracker click-and-hold script to handle `{required}`"
        );
    }

    // Legacy 2-click confirm state is removed.
    assert!(!html.contains("confirmClearAll"));
    assert!(!html.contains("Confirm Clear All?"));
}
