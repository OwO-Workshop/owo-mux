use super::*;
use gpui::{KeyUpEvent, Modifiers};
use owo_mux_core::{
    CmdODoubleTapOutcome, KITTY_FLAG_REPORT_ALL_KEYS, KITTY_FLAG_REPORT_EVENTS, TerminalKeyAction,
    TerminalKeyEvent,
};

/// Computes and pushes center-terminal and docked-helper drop acceptance flags into `bridge`.
pub(super) fn sync_drop_bridge_acceptance(
    bridge: &macos_window::TerminalDropBridge,
    controller: &CockpitController,
    center_is_terminal: bool,
    docked_helper_visible: bool,
    has_open_overlay: bool,
) {
    let active_session_id = controller.active_session_id();
    let can_accept_terminal_drop = center_is_terminal
        && active_session_id
            .and_then(|id| controller.session(id))
            .is_some_and(|session| session.external_app.is_none() && !session.is_webview())
        && !has_open_overlay;
    let can_accept_helper_drop =
        docked_helper_visible && controller.helper_session_id().is_some() && !has_open_overlay;
    bridge.set_can_accept_terminal_drop(can_accept_terminal_drop);
    bridge.set_can_accept_helper_drop(can_accept_helper_drop);
}

pub(super) fn record_drop_error(
    last_error: &mut Option<String>,
    last_toasted_error: &mut Option<String>,
    source: &str,
    session_id: Option<SessionId>,
    host_id: Option<&str>,
    message: String,
) {
    owo_mux_core::log_session_error(source, session_id, host_id, &message);
    *last_error = Some(message);
    *last_toasted_error = None;
}

pub(super) fn deliver_dropped_paste_in_runtime<
    S: owo_mux_core::SessionBackend,
    T: owo_mux_core::TerminalBackend,
>(
    runtime: &mut CockpitRuntime<S, T>,
    target_session_id: SessionId,
    formatted_paths: &str,
    clear_error_on_success: bool,
    last_error: &mut Option<String>,
    last_toasted_error: &mut Option<String>,
) -> bool {
    match runtime.send_paste_to_session(target_session_id, formatted_paths) {
        Ok(_) => {
            if clear_error_on_success {
                *last_error = None;
            }
            true
        }
        Err(err) => {
            record_drop_error(
                last_error,
                last_toasted_error,
                "dnd.deliver_paste",
                Some(target_session_id),
                None,
                err.to_string(),
            );
            false
        }
    }
}

/// Resolved clipboard paste priority:
/// - `Cmd+Shift+V` (`force_plain_text`): always plain text when available (never file URLs or images).
/// - `Cmd+V`: copied file URLs beat image/text; copied browser images (where an image UTI precedes
///   plain text, or `public.rtf` is absent alongside image + URL/HTML) beat plain text; otherwise
///   plain text beats raw image fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ClipboardPasteDecision {
    FileUrls(Vec<PathBuf>),
    PlainText(String),
    ImageFallback { fallback_text: Option<String> },
    Empty,
}

/// Returns `true` when the macOS pasteboard UTI list represents a copied image (e.g. browser "Copy Image")
/// that should take priority over accompanying plain-text URL/filename metadata on `Cmd+V`.
pub(super) fn should_prefer_pasteboard_image_over_text(types: &[String]) -> bool {
    let is_image_uti = |uti: &str| {
        matches!(
            uti,
            "public.png"
                | "public.tiff"
                | "public.jpeg"
                | "public.heic"
                | "com.compuserve.gif"
                | "org.webmproject.webp"
                | "com.adobe.pdf"
                | "NeXT TIFF v4.0 pasteboard type"
        ) || uti.starts_with("public.image")
    };
    let is_plain_text_uti = |uti: &str| {
        matches!(
            uti,
            "public.utf8-plain-text" | "NSStringPboardType" | "public.plain-text"
        )
    };
    let is_rtf_uti = |uti: &str| {
        matches!(
            uti,
            "public.rtf" | "com.apple.flat-rtfd" | "NeXT Rich Text Format v1.0 pasteboard type"
        )
    };
    let is_url_or_html_uti = |uti: &str| {
        matches!(
            uti,
            "public.html"
                | "Apple HTML pasteboard type"
                | "public.url"
                | "public.url-name"
                | "WebURLsWithTitlesPboardType"
        )
    };

    let first_image_idx = types.iter().position(|uti| is_image_uti(uti));
    let Some(img_idx) = first_image_idx else {
        return false;
    };
    let first_text_idx = types.iter().position(|uti| is_plain_text_uti(uti));
    if first_text_idx.is_none_or(|text_idx| img_idx < text_idx) {
        return true;
    }
    let has_rtf = types.iter().any(|uti| is_rtf_uti(uti));
    let has_url_or_html = types.iter().any(|uti| is_url_or_html_uti(uti));
    !has_rtf && has_url_or_html
}

/// Reads the ordered list of UTI type identifiers currently advertised on the macOS general pasteboard.
#[cfg(target_os = "macos")]
fn general_pasteboard_types() -> Vec<String> {
    let pasteboard = objc2_app_kit::NSPasteboard::generalPasteboard();
    let Some(types) = pasteboard.types() else {
        return Vec::new();
    };
    types.iter().map(|ty| ty.to_string()).collect()
}

#[cfg(not(target_os = "macos"))]
fn general_pasteboard_types() -> Vec<String> {
    Vec::new()
}

pub(super) fn decide_clipboard_paste(
    file_url_paths: Vec<PathBuf>,
    plain_text: Option<String>,
    prefer_image: bool,
    force_plain_text: bool,
) -> ClipboardPasteDecision {
    if force_plain_text {
        return match plain_text {
            Some(text) => ClipboardPasteDecision::PlainText(text),
            None => ClipboardPasteDecision::Empty,
        };
    }
    if !file_url_paths.is_empty() {
        ClipboardPasteDecision::FileUrls(file_url_paths)
    } else if prefer_image {
        ClipboardPasteDecision::ImageFallback {
            fallback_text: plain_text,
        }
    } else if let Some(text) = plain_text {
        ClipboardPasteDecision::PlainText(text)
    } else {
        ClipboardPasteDecision::ImageFallback {
            fallback_text: None,
        }
    }
}

/// Active plain `Cmd+<key>` shortcuts (without Ctrl, Option, or Shift) handled by `CockpitShell`.
///
/// Leaves macOS standard `Cmd+M` (Minimize) and `Cmd+S` (Save) un-hijacked, and maps `Cmd+K` to
/// terminal scrollback clear (Command Palette moved to `Cmd+Shift+P`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlainCommandShortcut {
    /// Spawns a new local Session (`Cmd+N`).
    NewSession,
    /// Closes the currently focused Session (`Cmd+W`).
    CloseSession,
    /// Cycles Left Sidebar and Right Drawer across all 4 panel layout states (`Cmd+B`).
    CyclePanelLayout,
    /// Clears scrollback and redraws the active terminal prompt (`Cmd+K`).
    ClearScrollback,
    /// Selects all visible terminal rows (`Cmd+A`).
    SelectAll,
    /// Copies the active terminal selection (`Cmd+C`).
    Copy,
    /// Cuts the active editable terminal prompt selection (`Cmd+X`); no-op on read-only output.
    Cut,
    /// Pastes clipboard text into the active terminal (`Cmd+V`).
    Paste,
}

/// Target closed when pressing `Cmd+W` in the main cockpit window (`RULE-024`, `RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CmdWTarget {
    /// Closes the currently active Center Stage artifact WebView tab.
    CloseCenterStageTab,
    /// Closes the active Session (terminal or webview) when no artifact tab is open.
    CloseSession(SessionId),
    /// Nothing to close when Terminal is active with no Sessions.
    None,
}

/// Resolves `Cmd+W` so an open Center Stage artifact tab closes before touching the active Session.
pub(super) fn resolve_cmd_w_target(
    center_view: &owo_mux_core::CenterStageView,
    active_session_id: Option<SessionId>,
) -> CmdWTarget {
    if center_view.artifact_path().is_some() {
        return CmdWTarget::CloseCenterStageTab;
    }
    match active_session_id {
        Some(session_id) => CmdWTarget::CloseSession(session_id),
        None => CmdWTarget::None,
    }
}

/// Returns `true` when `shortcut` is a standard text-edit command (`Cmd+A/C/X/V`) that should
/// bypass terminal handling so AppKit's responder chain delivers it to the focused `WKWebView`.
pub(super) const fn should_defer_plain_command_shortcut_to_webview(
    shortcut: PlainCommandShortcut,
    center_is_terminal: bool,
    docked_helper_focused: bool,
) -> bool {
    !center_is_terminal
        && !docked_helper_focused
        && matches!(
            shortcut,
            PlainCommandShortcut::ClearScrollback
                | PlainCommandShortcut::SelectAll
                | PlainCommandShortcut::Copy
                | PlainCommandShortcut::Cut
                | PlainCommandShortcut::Paste
        )
}

/// Resolves plain `Cmd+<key>` cockpit shortcuts while leaving macOS standard `Cmd+M` (Minimize), `Cmd+S` (Save), and retired `Cmd+1..9` unhandled.
pub(super) fn resolve_plain_command_shortcut(
    key: &str,
    modifiers: KeyModifiers,
) -> Option<PlainCommandShortcut> {
    if !modifiers.platform || modifiers.control || modifiers.alt || modifiers.shift {
        return None;
    }
    match key {
        "n" => Some(PlainCommandShortcut::NewSession),
        "w" => Some(PlainCommandShortcut::CloseSession),
        "b" | "B" => Some(PlainCommandShortcut::CyclePanelLayout),
        "k" | "K" => Some(PlainCommandShortcut::ClearScrollback),
        "a" | "A" => Some(PlainCommandShortcut::SelectAll),
        "c" | "C" => Some(PlainCommandShortcut::Copy),
        "x" | "X" => Some(PlainCommandShortcut::Cut),
        "v" | "V" => Some(PlainCommandShortcut::Paste),
        _ => None,
    }
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+Option+S` (without Ctrl or Shift) to toggle System Monitor (`ß` on US macOS Option+S).
pub(super) fn is_toggle_system_monitor_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.alt
        && !modifiers.control
        && !modifiers.shift
        && (key.eq_ignore_ascii_case("s") || key == "ß")
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+Shift+V` (without Ctrl or Option) to force plain-text clipboard paste.
pub(super) fn is_paste_plain_text_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && key.eq_ignore_ascii_case("v")
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+Shift+S` (without Ctrl or Option) to toggle the Session Tracker WebView Session.
pub(super) fn is_toggle_session_tracker_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && key.eq_ignore_ascii_case("s")
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+Option+Enter` (without Ctrl or Shift) to toggle non-native borderless full screen.
pub(super) fn is_toggle_borderless_fullscreen_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.alt
        && !modifiers.control
        && !modifiers.shift
        && matches!(key.to_ascii_lowercase().as_str(), "enter" | "return")
}

/// Returns `true` when a keydown should pass through un-stopped to AppKit `NSTextInputClient` / GPUI `EntityInputHandler`
/// so native macOS CJK IME, dead keys, and press-and-hold accent pickers drive text insertion without double-sending.
pub(super) fn is_ime_delegated_keystroke(
    key: &str,
    modifiers: KeyModifiers,
    option_as_alt: bool,
    kitty_flags: u8,
) -> bool {
    if (kitty_flags & KITTY_FLAG_REPORT_ALL_KEYS) != 0 {
        return false;
    }
    if modifiers.platform || modifiers.control {
        return false;
    }
    if modifiers.alt && option_as_alt {
        return false;
    }
    !matches!(
        key,
        "enter"
            | "return"
            | "tab"
            | "backspace"
            | "delete"
            | "escape"
            | "esc"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "insert"
            | "f1"
            | "f2"
            | "f3"
            | "f4"
            | "f5"
            | "f6"
            | "f7"
            | "f8"
            | "f9"
            | "f10"
            | "f11"
            | "f12"
            | "f13"
            | "f14"
            | "f15"
            | "f16"
            | "f17"
            | "f18"
            | "f19"
            | "f20"
            | "f21"
            | "f22"
            | "f23"
            | "f24"
            | "f25"
    )
}

/// Decision for routing a `KeyDownEvent` between GPUI's `EntityInputHandler` and direct PTY encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminalKeyImeRoute {
    /// Target `TerminalPane` holds GPUI focus with no blocking overlay; delegate to `EntityInputHandler`.
    DelegateToIme,
    /// Printable/IME keystroke arrived while the target `TerminalPane` lacked GPUI focus; restore focus and send directly.
    RestorePaneFocusAndSendDirectly,
    /// Non-IME keystroke or overlay blocking `EntityInputHandler`; send directly to the PTY.
    SendDirectly,
}

/// Resolves whether `CockpitShell::handle_key_down` should delegate to `EntityInputHandler`,
/// restore pane focus and send directly so the first keystroke is not dropped, or send directly.
pub(super) fn resolve_terminal_key_ime_route(
    key: &str,
    modifiers: KeyModifiers,
    option_as_alt: bool,
    kitty_flags: u8,
    pane_is_focused: bool,
    has_open_overlay: bool,
) -> TerminalKeyImeRoute {
    if !is_ime_delegated_keystroke(key, modifiers, option_as_alt, kitty_flags) {
        return TerminalKeyImeRoute::SendDirectly;
    }
    if has_open_overlay {
        return TerminalKeyImeRoute::SendDirectly;
    }
    if pane_is_focused {
        TerminalKeyImeRoute::DelegateToIme
    } else {
        TerminalKeyImeRoute::RestorePaneFocusAndSendDirectly
    }
}

/// Classifies a keystroke into a coarse `InputKeyKind` for `OWO_LOG=debug` diagnostics without exposing raw typed characters (`ADR-0002`).
pub(super) fn classify_input_key_kind(
    key: &str,
    modifiers: KeyModifiers,
) -> owo_mux_core::InputKeyKind {
    if modifiers.platform {
        return owo_mux_core::InputKeyKind::Shortcut;
    }
    if modifiers.control {
        return owo_mux_core::InputKeyKind::Control;
    }
    match key {
        "enter" | "return" | "tab" | "backspace" | "delete" | "escape" | "esc" => {
            owo_mux_core::InputKeyKind::Control
        }
        "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown" | "insert" => {
            owo_mux_core::InputKeyKind::Navigation
        }
        "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12"
        | "f13" | "f14" | "f15" | "f16" | "f17" | "f18" | "f19" | "f20" | "f21" | "f22" | "f23"
        | "f24" | "f25" => owo_mux_core::InputKeyKind::Function,
        _ => owo_mux_core::InputKeyKind::Printable,
    }
}

/// Stable lowercase pane label for structured `DEBUG` input logging.
const fn pane_role_log_label(role: TerminalPaneRole) -> &'static str {
    match role {
        TerminalPaneRole::Center => "center",
        TerminalPaneRole::Helper => "helper",
    }
}

/// Terminal font-size zoom actions matched from macOS `Cmd` keyboard shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminalZoomShortcut {
    /// Increase terminal font size (`Cmd+=`, `Cmd++`, `Cmd+Shift+=`, `Cmd+NumpadAdd`).
    ZoomIn,
    /// Decrease terminal font size (`Cmd-`, `Cmd+NumpadSubtract`).
    ZoomOut,
    /// Reset terminal font size to default `13 px` (`Cmd+0`, without `Shift`).
    Reset,
}

/// Resolves macOS terminal font-size zoom shortcuts (`Cmd+`/`Cmd=`, `Cmd-`, `Cmd+0`), leaving `Cmd+Shift+0`
/// free for `ResetLayout` and rejecting `Ctrl`/`Alt` combinations.
pub(super) fn resolve_terminal_zoom_shortcut(
    key: &str,
    modifiers: KeyModifiers,
) -> Option<TerminalZoomShortcut> {
    if !modifiers.platform || modifiers.control || modifiers.alt {
        return None;
    }
    match key.trim().to_ascii_lowercase().as_str() {
        "+" | "=" | "equal" | "plus" | "numpadadd" | "kp_add" => Some(TerminalZoomShortcut::ZoomIn),
        "-" | "minus" | "numpadsubtract" | "kp_subtract" if !modifiers.shift => {
            Some(TerminalZoomShortcut::ZoomOut)
        }
        "0" | "numpad0" | "kp_0" if !modifiers.shift => Some(TerminalZoomShortcut::Reset),
        _ => None,
    }
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+R` or `Cmd+Shift+R` anywhere without `Ctrl` or `Alt`.
pub(super) fn is_refresh_all_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform && !modifiers.control && !modifiers.alt && key.eq_ignore_ascii_case("r")
}

/// Returns `true` when `(key, modifiers)` matches the `Cmd+\` shortcut toggling the Left Sessions Sidebar.
pub(super) fn is_toggle_sidebar_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift && key == "\\"
}

/// Returns `true` when `(key, modifiers)` matches `Cmd+Option+Shift+C` (Copy as Markdown, #375). Option can turn
/// the key into `ç`/`Ç` on some layouts, so those count too.
pub(super) fn is_copy_as_markdown_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.shift
        && modifiers.alt
        && !modifiers.control
        && (key.eq_ignore_ascii_case("c") || key == "ç" || key == "Ç")
}

/// Returns `true` when `(key, modifiers)` matches the `Cmd+Shift+C` smart visible-screen copy shortcut.
pub(super) fn is_copy_visible_screen_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && key.eq_ignore_ascii_case("c")
}

/// Returns `true` when `Cmd` alone is held (without `Ctrl`, `Alt`, or `Shift`) for terminal link hover and open.
pub(super) const fn is_cmd_link_modifier_active(modifiers: KeyModifiers) -> bool {
    modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift
}

/// Returns `true` when a left mouse-down event is a plain `Cmd+Click` gesture for opening URLs.
pub(super) const fn is_cmd_click_open_url_gesture(
    click_count: usize,
    modifiers: KeyModifiers,
) -> bool {
    click_count >= 1 && is_cmd_link_modifier_active(modifiers)
}

/// Arms one `CVDisplayLink`-aligned frame of selection-drag autoscroll for `role`, re-arming while the shell asks for more.
pub(super) fn arm_drag_autoscroll_frame(
    window: &mut Window,
    entity: gpui::WeakEntity<CockpitShell>,
    role: TerminalPaneRole,
) {
    window.on_next_frame(move |window, cx| {
        // A dropped shell (`Err`) ends the loop on purpose; there is nothing left to scroll.
        if matches!(
            entity.update(cx, |shell, cx| shell.drag_autoscroll_frame(role, cx)),
            Ok(true)
        ) {
            arm_drag_autoscroll_frame(window, entity, role);
        }
    });
}

/// Returns `true` when `Shift+Click` should extend an existing selection (disabled during Shift-bypass inside mouse-tracking TUIs).
pub(super) const fn should_extend_selection_on_shift_click(
    shift: bool,
    mouse_tracking: bool,
) -> bool {
    shift && !mouse_tracking
}

/// Converts GPUI modifier flags into platform-neutral `KeyModifiers`.
pub(crate) const fn to_key_modifiers(modifiers: gpui::Modifiers) -> KeyModifiers {
    KeyModifiers {
        control: modifiers.control,
        alt: modifiers.alt,
        shift: modifiers.shift,
        platform: modifiers.platform,
    }
}

/// Maps a GPUI pointer `MouseButton` to a core `TerminalMouseButton` for terminal mouse reporting.
pub(super) const fn to_terminal_mouse_button(button: MouseButton) -> Option<TerminalMouseButton> {
    match button {
        MouseButton::Left => Some(TerminalMouseButton::Left),
        MouseButton::Middle => Some(TerminalMouseButton::Middle),
        MouseButton::Right => Some(TerminalMouseButton::Right),
        _ => None,
    }
}

impl CockpitShell {
    /// Synchronizes `TerminalDropBridge` acceptance flags for center terminal and docked helper drops.
    pub(crate) fn sync_terminal_drop_bridge_acceptance(&self, cx: &App) {
        let controller = self.runtime.controller();
        sync_drop_bridge_acceptance(
            &self.terminal_drop_bridge,
            controller,
            self.center_webview.is_terminal(),
            self.is_docked_helper_visible(),
            self.has_open_overlay(cx),
        );
    }

    /// Extracts `role`'s active selection text, reading scrollback for rows no longer on screen, or `None` if nothing is selected.
    pub(super) fn selected_pane_text(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, CoreError> {
        if !self.ensure_fresh_pane_snapshot(role, cx) {
            return Err(CoreError::backend(
                "terminal copy",
                self.last_error.clone().unwrap_or_default(),
            ));
        }
        let session_id = self.pane_session_id(role);
        let (active_selection, snapshot) = {
            let pane = self.pane_entity(role).read(cx);
            (
                pane.selection.anchored_selection_for(session_id),
                pane.cached_snapshot.clone(),
            )
        };
        resolve_anchored_copy_text(snapshot.as_deref(), active_selection, |start, end| {
            match role {
                TerminalPaneRole::Center => self.runtime.active_scrollback_text(start, end),
                // shortcut: CockpitRuntime only exposes active_scrollback_text; add session_scrollback_text when helper scroll-off copy is needed.
                TerminalPaneRole::Helper => Ok(None),
            }
        })
    }

    /// Writes `text` to the system clipboard when non-empty and clears any visible error banner.
    pub(crate) fn copy_text_to_clipboard(&mut self, text: String, cx: &mut Context<Self>) {
        if !text.is_empty() {
            self.clipboard_writer.write(text);
            if self.last_error.take().is_some() {
                cx.notify();
            }
        }
    }

    /// Writes `role`'s active terminal selection (if any) to the system clipboard and clears `last_error`.
    pub(crate) fn copy_selected_pane_text(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) {
        match self.selected_pane_text(role, cx) {
            Ok(Some(text)) => self.copy_text_to_clipboard(text, cx),
            Ok(None) => {}
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Copies `role`'s active selection as markdown (#375): its source blocks from a bound local Claude pane's
    /// transcript, else the converted render. The transcript read runs `ps` and file I/O on a Utility queue.
    /// Copies nothing when the window closed mid-copy.
    pub(crate) fn copy_selected_pane_text_as_markdown(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) {
        let selected = match self.selected_pane_text(role, cx) {
            Ok(Some(text)) => text,
            Ok(None) => return,
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
                return;
            }
        };
        let probe = self.local_claude_probe_target_for_session(self.pane_session_id(role));
        cx.spawn(async move |this, cx| {
            let markdown = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let transcript = probe.as_ref().and_then(read_local_claude_transcript_tail);
                selection_to_markdown(&selected, transcript.as_deref())
            })
            .await;
            let _ = this.update(cx, |shell, cx| shell.copy_text_to_clipboard(markdown, cx));
        })
        .detach();
    }

    /// No-op for `Cmd+X` on read-only terminal grids (dismisses any open terminal context menu without mutating the PTY).
    pub(super) fn cut_selected_terminal_text(&mut self, cx: &mut Context<Self>) {
        if self.dismiss_all_terminal_context_menus(cx) {
            cx.notify();
        }
    }

    /// Copies `role`'s active selection when non-empty, otherwise copies its trimmed visible terminal screen (`Cmd+Shift+C`).
    pub(super) fn copy_visible_or_selected_pane_text(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) {
        let selected = match self.selected_pane_text(role, cx) {
            Ok(selected) => selected,
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
                return;
            }
        };
        let session_id = self.pane_session_id(role);
        match resolve_cmd_shift_c_copy_text(selected, || match session_id {
            Some(sid) => self.runtime.session_visible_text(sid).map(Some),
            None => Ok(None),
        }) {
            Ok(Some(text)) => self.copy_text_to_clipboard(text, cx),
            Ok(None) => {}
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Copies `role`'s full trimmed visible screen text via `CockpitRuntime::session_visible_text`.
    pub(crate) fn copy_visible_pane_text(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.pane_session_id(role) else {
            return;
        };
        match self.runtime.session_visible_text(session_id) {
            Ok(text) if !text.is_empty() => self.copy_text_to_clipboard(text, cx),
            Ok(_) => {}
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Dismisses any terminal context menu and pastes clipboard files, images, or text into `role` (`Center` or `Helper`).
    pub(crate) fn paste_clipboard_to_pane(
        &mut self,
        role: TerminalPaneRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.paste_clipboard_to_pane_with_mode(role, false, window, cx);
    }

    /// Pastes clipboard into `role` (`Center` or `Helper`); when `force_plain_text` is `true` (`Cmd+Shift+V`),
    /// always pastes plain text and skips file URL / image handling.
    pub(super) fn paste_clipboard_to_pane_with_mode(
        &mut self,
        role: TerminalPaneRole,
        force_plain_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closed_menu = self.dismiss_all_terminal_context_menus(cx);
        self.clipboard_writer.flush();
        let Some(target_id) = self.pane_session_id(role) else {
            if closed_menu {
                cx.notify();
            }
            return;
        };
        let drop_target = role.drop_target();
        let file_url_paths = if force_plain_text {
            Vec::new()
        } else {
            macos_window::extract_general_pasteboard_file_url_paths()
        };
        let prefer_image = if force_plain_text || !file_url_paths.is_empty() {
            false
        } else {
            should_prefer_pasteboard_image_over_text(&general_pasteboard_types())
        };
        let plain_text = if file_url_paths.is_empty() {
            cx.read_from_clipboard().and_then(|item| item.text())
        } else {
            None
        };
        let text = match decide_clipboard_paste(
            file_url_paths,
            plain_text,
            prefer_image,
            force_plain_text,
        ) {
            ClipboardPasteDecision::FileUrls(paths) => {
                self.handle_terminal_file_drop_paths(drop_target, paths, false, cx);
                self.focus_pane(role, window, cx);
                return;
            }
            ClipboardPasteDecision::PlainText(text) => text,
            ClipboardPasteDecision::ImageFallback { fallback_text } => {
                match macos_window::extract_general_pasteboard_image_drop_paths(
                    &self.terminal_drop_bridge,
                ) {
                    Ok(paths) if !paths.is_empty() => {
                        self.handle_terminal_file_drop_paths(drop_target, paths, false, cx);
                        self.focus_pane(role, window, cx);
                        return;
                    }
                    Ok(_) => {
                        if let Some(text) = fallback_text {
                            text
                        } else {
                            if closed_menu {
                                cx.notify();
                            }
                            return;
                        }
                    }
                    Err(err) => {
                        owo_mux_core::log_session_error(
                            "dnd.clipboard_image",
                            Some(target_id),
                            None,
                            &err,
                        );
                        self.set_last_error("cockpit.terminal_input", err);
                        cx.notify();
                        return;
                    }
                }
            }
            ClipboardPasteDecision::Empty => {
                if closed_menu {
                    cx.notify();
                }
                return;
            }
        };
        let bracketed = match self.runtime.session_terminal_modes(target_id) {
            Ok((bracketed, _)) => bracketed,
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
                return;
            }
        };
        if !self.app_settings.terminal.clipboard_paste_protection
            || !is_unsafe_paste(&text, bracketed)
        {
            self.paste_text_to_pane(role, &text, cx);
            self.focus_pane(role, window, cx);
            if closed_menu {
                self.notify_panels(PanelDirtyMask::SHELL_CHROME, cx);
            }
            owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
                source: "input.paste",
                focused_pane: pane_role_log_label(role),
                key_kind: owo_mux_core::InputKeyKind::Paste,
                ime_active: self
                    .pane_entity(role)
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
                    && !self.has_open_overlay(cx),
                handled: true,
                drop_reason: None,
            });
            return;
        }
        if self.paste_confirm_pending {
            return;
        }
        self.paste_confirm_pending = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            "Paste multiple lines?",
            Some("The program in this terminal has not enabled bracketed paste, so each line will run as its own command."),
            &["Paste", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let confirmed = matches!(answer.await, Ok(0));
            let _ = this.update(cx, |shell, cx| {
                shell.paste_confirm_pending = false;
                shell.schedule_pane_focus(role, cx);
                if !confirmed {
                    return;
                }
                let current_target = shell.pane_session_id(role);
                if current_target == Some(target_id) {
                    shell.paste_text_to_pane(role, &text, cx);
                } else {
                    shell.set_last_error(
                        "cockpit.terminal_input",
                        "Paste cancelled: the active Session changed",
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Pastes clipboard into whichever terminal pane (`Center` or `Helper`) currently holds focus.
    pub(super) fn paste_clipboard_to_active(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let role = self.focused_terminal_role(cx);
        self.paste_clipboard_to_pane(role, window, cx);
    }

    /// Sends `text` into `role`'s bound terminal PTY, clearing selection and refreshing snapshot/cursor blink.
    pub(super) fn paste_text_to_pane(
        &mut self,
        role: TerminalPaneRole,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(target_id) = self.pane_session_id(role) else {
            return;
        };
        let now_ms = self.elapsed_ms();
        self.runtime.set_timestamp_ms(now_ms);
        match self.runtime.send_paste_to_session(target_id, text) {
            Ok(written) if written > 0 => {
                self.last_error = None;
                self.pane_entity(role).update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.selection.clear();
                });
                let _ = self.reset_pane_cursor_blink_solid(role, now_ms, cx);
                self.sync_terminal_bridge(now_ms);
                self.reschedule_deadline_timer_if_sooner(cx);
                self.notify_panels(role.dirty_mask(), cx);
            }
            Ok(_) => {}
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Releases any currently reported TUI mouse button on `role` (emitting `TerminalMouseAction::Release`)
    /// before clearing drag/context-menu interaction state, preventing stuck mouse buttons across window blur.
    pub(super) fn release_reported_mouse_and_end_interaction(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.pane_session_id(role);
        let reported = self.pane_entity(role).update(cx, |pane, _| {
            let button = pane.selection.reported_button_for(session_id)?;
            pane.selection
                .take_reported_button_if_matches(session_id, button)
                .then_some((button, pane.last_pointer_position.unwrap_or_default()))
        });
        if let Some((button, position)) = reported {
            self.dispatch_pane_mouse_event(
                role,
                TerminalMouseAction::Release,
                Some(button),
                Modifiers::default(),
                position,
                false,
                true,
                cx,
            );
        }
        self.pane_entity(role)
            .update(cx, |pane, _| pane.selection.end_interaction());
    }

    /// Refreshes `role`'s cached snapshot if stale and selects its entire visible viewport.
    pub(super) fn select_all_pane_text(&mut self, role: TerminalPaneRole, cx: &mut Context<Self>) {
        let Some(session_id) = self.pane_session_id(role) else {
            return;
        };
        if !self.ensure_fresh_pane_snapshot(role, cx) {
            cx.notify();
            return;
        }
        let selected = self.pane_entity(role).update(cx, |pane, _| {
            let Some(snapshot) = pane.cached_snapshot.clone() else {
                return false;
            };
            pane.selection.select_all(session_id, &snapshot);
            true
        });
        if selected {
            self.notify_panels(role.dirty_mask(), cx);
        }
    }

    /// Focuses `role`'s terminal pane, dismisses overlays/inline editors, and routes left mouse-down to `Cmd+Click`
    /// safe URL opening, TUI mouse reporting, Option+Click cursor positioning, or local text selection with Shift bypass.
    pub(crate) fn handle_pane_mouse_down(
        &mut self,
        role: TerminalPaneRole,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_active_drag() {
            return;
        }
        let session_id = self.pane_session_id(role);
        let had_open_overlay = self.has_open_overlay(cx);
        let had_dismissible_state = had_open_overlay
            || self.sidebar_rename.is_some()
            || self
                .pane_entity(role)
                .read(cx)
                .selection
                .has_selection_for(session_id);
        self.focus_pane_from_pointer(role, window, cx);
        let _ = self.dismiss_all_terminal_context_menus(cx);

        let Some(session_id) = session_id else {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.selection.clear());
            cx.notify();
            return;
        };
        if is_cmd_click_open_url_gesture(event.click_count, to_key_modifiers(event.modifiers)) {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.selection.clear());
            if !had_open_overlay
                && let Some(link) = self.resolve_pane_link_at(role, event.position, cx)
            {
                self.last_error = None;
                cx.open_url(&link.url);
            }
            self.pane_entity(role)
                .update(cx, |pane, _| pane.hovered_link = None);
            cx.notify();
            return;
        }
        let mouse_tracking = self.query_pane_mouse_tracking(role, cx);
        if mouse_tracking && !event.modifiers.shift {
            if had_open_overlay {
                cx.notify();
                return;
            }
            self.forward_pane_mouse_press(role, session_id, TerminalMouseButton::Left, event, cx);
            return;
        }
        let Some((cell, scrollback)) = ({
            let pane = self.pane_entity(role).read(cx);
            pane.cached_snapshot.as_deref().and_then(|snapshot| {
                let cell = pane.selection.hit_test(event.position, snapshot)?;
                Some((cell, snapshot.scrollback))
            })
        }) else {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.selection.clear());
            cx.notify();
            return;
        };

        let is_option_click = !mouse_tracking
            && role == TerminalPaneRole::Center
            && event.click_count == 1
            && event.modifiers.alt
            && !event.modifiers.shift
            && !event.modifiers.control
            && !event.modifiers.platform;
        if is_option_click {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.selection.clear());
            self.dispatch_click_to_cursor(cell, ClickCursorTrigger::OptionClick, cx);
            cx.notify();
            return;
        }

        self.pane_entity(role).update(cx, |pane, _| {
            pane.selection.handle_left_mouse_down(
                session_id,
                cell,
                event.click_count,
                should_extend_selection_on_shift_click(event.modifiers.shift, mouse_tracking),
                scrollback,
            );
            let is_plain_single_click = !mouse_tracking
                && role == TerminalPaneRole::Center
                && !had_dismissible_state
                && event.click_count == 1
                && !event.modifiers.shift
                && !event.modifiers.alt
                && !event.modifiers.control
                && !event.modifiers.platform;
            if is_plain_single_click {
                pane.selection.arm_click_to_cursor(session_id, cell);
            }
        });
        cx.notify();
    }

    /// Focuses `role`'s terminal pane and forwards middle mouse-down to TUI mouse reporting unless bypassed with Shift.
    pub(crate) fn handle_pane_middle_click(
        &mut self,
        role: TerminalPaneRole,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_active_drag() {
            return;
        }
        let session_id = self.pane_session_id(role);
        let had_open_overlay = self.has_open_overlay(cx);
        self.focus_pane_from_pointer(role, window, cx);
        let _ = self.dismiss_all_terminal_context_menus(cx);
        let Some(session_id) = session_id else {
            return;
        };
        if !had_open_overlay && self.query_pane_mouse_tracking(role, cx) && !event.modifiers.shift {
            self.forward_pane_mouse_press(role, session_id, TerminalMouseButton::Middle, event, cx);
        } else {
            cx.notify();
        }
    }

    /// Focuses `role`'s terminal pane and either forwards right mouse-down to TUI mouse reporting or opens the contextual smart-copy menu at the clicked cell.
    pub(crate) fn handle_pane_right_click(
        &mut self,
        role: TerminalPaneRole,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_active_drag() {
            return;
        }
        let session_id = self.pane_session_id(role);
        let had_open_overlay = self.has_open_overlay(cx);
        self.focus_pane_from_pointer(role, window, cx);
        let _ = self.dismiss_all_terminal_context_menus(cx);
        self.pane_entity(role)
            .update(cx, |pane, _| pane.hovered_link = None);
        if let Some(session_id) = session_id {
            if !had_open_overlay
                && self.query_pane_mouse_tracking(role, cx)
                && !event.modifiers.shift
            {
                self.forward_pane_mouse_press(
                    role,
                    session_id,
                    TerminalMouseButton::Right,
                    event,
                    cx,
                );
                return;
            }
            let (snapshot, cell) = if self.ensure_fresh_pane_snapshot(role, cx) {
                let pane = self.pane_entity(role).read(cx);
                let snapshot = pane.cached_snapshot.clone();
                let cell = snapshot
                    .as_deref()
                    .and_then(|snap| pane.selection.hit_test(event.position, snap));
                (snapshot, cell)
            } else {
                (None, None)
            };
            let (target, word, line, output_block) = if let (Some(snapshot), Some(clicked_cell)) =
                (snapshot.as_deref(), cell)
            {
                let osc8_result = self
                    .runtime
                    .terminal(session_id)
                    .map(|term| term.hyperlink_at(clicked_cell.col, clicked_cell.row));
                let osc8_hyperlink = match osc8_result {
                    Some(Ok(uri)) => uri,
                    Some(Err(err)) => {
                        self.set_last_error("cockpit.terminal_input", err.to_string());
                        None
                    }
                    None => None,
                };
                let output_result = self
                    .runtime
                    .terminal(session_id)
                    .map(|term| term.output_block_at(Some(clicked_cell.row)));
                let output_block = match output_result {
                    Some(Ok(output)) => output,
                    Some(Err(err)) => {
                        self.set_last_error("cockpit.terminal_input", err.to_string());
                        None
                    }
                    None => None,
                };
                (
                    resolve_smart_copy_target(snapshot, clicked_cell, osc8_hyperlink.as_deref()),
                    extract_word_at(snapshot, clicked_cell),
                    extract_logical_line_at(snapshot, clicked_cell),
                    output_block,
                )
            } else {
                let output_result = self
                    .runtime
                    .terminal(session_id)
                    .map(|term| term.output_block_at(None));
                let output_block = match output_result {
                    Some(Ok(output)) => output,
                    Some(Err(err)) => {
                        self.set_last_error("cockpit.terminal_input", err.to_string());
                        None
                    }
                    None => None,
                };
                (None, None, None, output_block)
            };
            let has_selection = self
                .pane_entity(role)
                .read(cx)
                .selection
                .has_selection_for(Some(session_id));
            let markdown_copy = has_selection
                && (self
                    .local_claude_probe_target_for_session(Some(session_id))
                    .is_some()
                    || match self.selected_pane_text(role, cx) {
                        Ok(text) => text.is_some_and(|text| has_markdown_structure(&text)),
                        Err(err) => {
                            self.set_last_error("cockpit.terminal_input", err.to_string());
                            false
                        }
                    });
            self.pane_entity(role).update(cx, |pane, _| {
                pane.selection.open_context_menu(
                    session_id,
                    TerminalContextMenuState {
                        position: event.position,
                        target,
                        word,
                        line,
                        output_block,
                        markdown_copy,
                    },
                );
            });
        }
        cx.notify();
    }

    /// Resolves a safe browser-openable terminal link and its viewport cell underline spans at `position` inside `role`.
    pub(super) fn resolve_pane_link_at(
        &mut self,
        role: TerminalPaneRole,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<TerminalLinkSpan> {
        let session_id = self.pane_session_id(role)?;
        if self.has_open_overlay(cx)
            || !self
                .pane_entity(role)
                .read(cx)
                .selection
                .contains_point(position)
            || !self.ensure_fresh_pane_snapshot(role, cx)
        {
            return None;
        }
        let (snapshot, cell) = {
            let pane = self.pane_entity(role).read(cx);
            let snapshot = Arc::clone(pane.cached_snapshot.as_ref()?);
            if !pane.selection.is_on_grid_row(position, snapshot.rows) {
                return None;
            }
            let cell = pane.selection.hit_test(position, &snapshot)?;
            (snapshot, cell)
        };
        resolve_cmd_hover_link(&snapshot, cell, |col, row| {
            let term = self.runtime.terminal(session_id)?;
            match term.hyperlink_at(col, row) {
                Ok(uri) => uri,
                Err(err) => {
                    self.set_last_error("cockpit.terminal_input", err.to_string());
                    None
                }
            }
        })
    }

    /// Recomputes `hovered_link` for `role` at `(position, modifiers)`, notifying only that pane when it changes.
    pub(super) fn update_pane_hovered_link(
        &mut self,
        role: TerminalPaneRole,
        position: Option<Point<Pixels>>,
        modifiers: KeyModifiers,
        cx: &mut Context<Self>,
    ) {
        let is_dragging = self.pane_entity(role).read(cx).selection.is_dragging();
        let next_link = if is_cmd_link_modifier_active(modifiers)
            && !is_dragging
            && !self.right_drawer_resize.is_dragging()
            && self.sidebar_drag.is_none()
            && !cx.has_active_drag()
        {
            position.and_then(|pos| self.resolve_pane_link_at(role, pos, cx))
        } else {
            None
        };
        let changed = self.pane_entity(role).update(cx, |pane, _| {
            if pane.hovered_link != next_link {
                pane.hovered_link = next_link;
                true
            } else {
                false
            }
        });
        if changed {
            self.notify_panels(role.dirty_mask(), cx);
        }
    }

    /// Clears `hovered_link` (and optionally `last_pointer_position`) on `role`, notifying only on state change.
    pub(crate) fn clear_pane_hovered_link(
        &mut self,
        role: TerminalPaneRole,
        clear_pointer_pos: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = self.pane_entity(role).update(cx, |pane, _| {
            if clear_pointer_pos {
                pane.last_pointer_position = None;
            }
            pane.hovered_link.take().is_some()
        });
        if changed {
            self.notify_panels(role.dirty_mask(), cx);
        }
    }

    /// Tracks the latest pointer coordinate over `role`'s terminal canvas and refreshes `Cmd`-hovered link state.
    pub(crate) fn handle_pane_mouse_move(
        &mut self,
        role: TerminalPaneRole,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane_entity(role).update(cx, |pane, _| {
            pane.last_pointer_position = Some(event.position)
        });
        self.update_pane_hovered_link(
            role,
            Some(event.position),
            to_key_modifiers(event.modifiers),
            cx,
        );
    }

    /// Refreshes or clears `Cmd`-hovered terminal link underlines and preview immediately when modifier keys change.
    pub(super) fn handle_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = to_key_modifiers(event.modifiers);
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            if !is_cmd_link_modifier_active(modifiers) {
                self.clear_pane_hovered_link(role, false, cx);
            } else {
                let pointer_pos = self.pane_entity(role).read(cx).last_pointer_position;
                self.update_pane_hovered_link(role, pointer_pos, modifiers, cx);
            }
        }
    }

    /// Routes root pointer movement to active right-drawer resize drags and Sidebar Session/Folder drags first, falling back to terminal text selection drags across both panes.
    pub(super) fn handle_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.webview_cursor_preserved {
            self.webview_cursor_preserved = false;
            window.refresh();
        }
        if self.mouse_hidden_while_typing {
            self.mouse_hidden_while_typing = false;
            self.notify_panels(
                PanelDirtyMask::TERMINAL.union(PanelDirtyMask::RIGHT_DRAWER),
                cx,
            );
        }
        if self.right_drawer_resize.is_dragging() {
            self.clear_pane_hovered_link(TerminalPaneRole::Center, true, cx);
            self.clear_pane_hovered_link(TerminalPaneRole::Helper, true, cx);
            self.handle_resize_drag_mouse_move(event, window, cx);
            return;
        }
        if self.handle_sidebar_drag_mouse_move(event, cx) {
            self.clear_pane_hovered_link(TerminalPaneRole::Center, true, cx);
            self.clear_pane_hovered_link(TerminalPaneRole::Helper, true, cx);
            return;
        }
        if cx.has_active_drag() {
            for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
                self.clear_pane_hovered_link(role, true, cx);
                self.pane_entity(role)
                    .update(cx, |pane, _| pane.selection.end_drag());
            }
            return;
        }
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            if role == TerminalPaneRole::Helper && !self.is_docked_helper_visible() {
                continue;
            }
            let session_id = self.pane_session_id(role);
            let is_dragging = self.pane_entity(role).read(cx).selection.is_dragging();
            if is_dragging {
                self.clear_pane_hovered_link(role, false, cx);
                let changed = self.pane_entity(role).update(cx, |pane, _| {
                    let snapshot = pane.cached_snapshot.clone();
                    pane.selection.handle_mouse_drag(
                        session_id,
                        event.position,
                        event.dragging(),
                        snapshot.as_deref(),
                    )
                });
                if changed {
                    self.notify_panels(role.scroll_dirty_mask(false), cx);
                }
                self.arm_pane_drag_autoscroll(role, event.position, window, cx);
                return;
            }
            if !self
                .pane_entity(role)
                .read(cx)
                .selection
                .contains_point(event.position)
            {
                self.clear_pane_hovered_link(role, true, cx);
            }
            if let Some(button) = self
                .pane_entity(role)
                .read(cx)
                .selection
                .reported_button_for(session_id)
            {
                let still_held =
                    event.pressed_button.and_then(to_terminal_mouse_button) == Some(button);
                if !still_held {
                    let _ = self.pane_entity(role).update(cx, |pane, _| {
                        pane.selection
                            .take_reported_button_if_matches(session_id, button)
                    });
                    self.dispatch_pane_mouse_event(
                        role,
                        TerminalMouseAction::Release,
                        Some(button),
                        event.modifiers,
                        event.position,
                        false,
                        true,
                        cx,
                    );
                    return;
                }
                self.dispatch_pane_mouse_event(
                    role,
                    TerminalMouseAction::Motion,
                    Some(button),
                    event.modifiers,
                    event.position,
                    true,
                    false,
                    cx,
                );
                return;
            }
            if !event.modifiers.shift
                && !self.has_open_overlay(cx)
                && self
                    .pane_entity(role)
                    .read(cx)
                    .selection
                    .contains_point(event.position)
                && self.query_pane_mouse_tracking(role, cx)
            {
                self.dispatch_pane_mouse_event(
                    role,
                    TerminalMouseAction::Motion,
                    None,
                    event.modifiers,
                    event.position,
                    false,
                    false,
                    cx,
                );
            }
        }
    }

    /// Points drag autoscroll for `role` at `position`, arming its display-link loop once the drag enters an edge zone.
    pub(super) fn arm_pane_drag_autoscroll(
        &mut self,
        role: TerminalPaneRole,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let should_arm = self.pane_entity(role).update(cx, |pane, _| {
            if let Some(autoscroll) = pane.drag_autoscroll.as_mut() {
                autoscroll.pointer = position;
                return false;
            }
            if !pane.selection.is_dragging() || pane.selection.drag_autoscroll_lines(position) == 0
            {
                return false;
            }
            pane.drag_autoscroll = Some(DragAutoscroll {
                pointer: position,
                last_scroll: None,
            });
            true
        });
        if should_arm {
            arm_drag_autoscroll_frame(window, cx.entity().downgrade(), role);
        }
    }

    /// Runs one display-link autoscroll frame for `role` at the held pointer, returning `true` to keep the loop armed.
    pub(super) fn drag_autoscroll_frame(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) -> bool {
        let session_id = self.pane_session_id(role);
        let Some((autoscroll, lines, before)) = ({
            let pane = self.pane_entity(role).read(cx);
            pane.drag_autoscroll.map(|autoscroll| {
                let lines = if pane.selection.is_dragging_session(session_id) {
                    pane.selection.drag_autoscroll_lines(autoscroll.pointer)
                } else {
                    0
                };
                let before = pane.cached_snapshot.as_deref().map(|snap| snap.scrollback);
                (autoscroll, lines, before)
            })
        }) else {
            return false;
        };
        let now = Instant::now();
        let since_last = autoscroll.last_scroll.map(|last| now.duration_since(last));
        let (lines, dirty) = match drag_autoscroll_tick(role, lines, since_last) {
            PaneDragAutoscrollTick::Stop => {
                self.pane_entity(role)
                    .update(cx, |pane, _| pane.drag_autoscroll = None);
                return false;
            }
            PaneDragAutoscrollTick::Wait => return true,
            PaneDragAutoscrollTick::Scroll { lines, dirty } => (lines, dirty),
        };
        let Some(sid) = session_id else {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.drag_autoscroll = None);
            return false;
        };
        if let Err(err) = self
            .runtime
            .scroll_session_viewport(sid, TerminalScroll::Delta(lines))
        {
            self.set_last_error("cockpit.terminal_input", err.to_string());
            self.pane_entity(role)
                .update(cx, |pane, _| pane.drag_autoscroll = None);
            cx.notify();
            return false;
        }
        self.mark_pane_snapshot_dirty(role, cx);
        if !self.ensure_fresh_pane_snapshot(role, cx) {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.drag_autoscroll = None);
            cx.notify();
            return false;
        }
        // Disarm at the scrollback top or live bottom instead of rebuilding a snapshot every 15 ms; the next move re-arms.
        let at_edge = self
            .pane_entity(role)
            .read(cx)
            .cached_snapshot
            .as_deref()
            .map(|snapshot| snapshot.scrollback)
            == before;
        if at_edge {
            self.pane_entity(role)
                .update(cx, |pane, _| pane.drag_autoscroll = None);
            return false;
        }
        self.pane_entity(role).update(cx, |pane, _| {
            let snapshot = pane.cached_snapshot.clone();
            pane.selection.handle_mouse_drag(
                session_id,
                autoscroll.pointer,
                true,
                snapshot.as_deref(),
            );
            pane.drag_autoscroll = Some(DragAutoscroll {
                last_scroll: Some(now),
                ..autoscroll
            });
        });
        self.notify_panels(dirty, cx);
        true
    }

    /// Finalizes any active right-drawer resize drag, TUI mouse release reporting, local text-selection drag, or plain zero-drag single click-to-position cursor.
    pub(super) fn handle_root_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
            cx.notify();
            return;
        }
        if event.button == MouseButton::Left && self.cancel_close_button_hold(None, cx) {
            return;
        }
        if self.handle_sidebar_drag_mouse_up(event, window, cx) {
            return;
        }
        if let Some(button) = to_terminal_mouse_button(event.button) {
            for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
                let session_id = self.pane_session_id(role);
                let matched = self.pane_entity(role).update(cx, |pane, _| {
                    pane.selection
                        .take_reported_button_if_matches(session_id, button)
                });
                if matched {
                    self.dispatch_pane_mouse_event(
                        role,
                        TerminalMouseAction::Release,
                        Some(button),
                        event.modifiers,
                        event.position,
                        false,
                        true,
                        cx,
                    );
                    return;
                }
            }
        }

        if event.button != MouseButton::Left {
            return;
        }

        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            let session_id = self.pane_session_id(role);
            let (was_dragging, click_target) = self.pane_entity(role).update(cx, |pane, _| {
                let was_dragging = pane.selection.is_dragging();
                let snapshot = pane.cached_snapshot.clone();
                let target = pane.selection.take_click_to_cursor_target(
                    session_id,
                    event.position,
                    snapshot.as_deref(),
                );
                (was_dragging, target)
            });
            if let Some(target_cell) = click_target
                && role == TerminalPaneRole::Center
            {
                self.dispatch_click_to_cursor(target_cell, ClickCursorTrigger::PlainClick, cx);
            } else if was_dragging && self.app_settings.terminal.copy_on_select {
                self.copy_pane_selection_to_clipboard(role, cx);
            }
        }
    }

    /// Copies `role`'s active terminal text selection to the macOS clipboard when non-empty.
    pub(super) fn copy_pane_selection_to_clipboard(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) {
        match self.selected_pane_text(role, cx) {
            Ok(Some(text)) => self.clipboard_writer.write(text),
            Ok(None) => {}
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Focuses `role`'s terminal pane (`Center` or `Helper`) via its native GPUI `FocusHandle`.
    pub(crate) fn focus_pane(
        &mut self,
        role: TerminalPaneRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match role {
            TerminalPaneRole::Center => self.focus_center_terminal(window, cx),
            TerminalPaneRole::Helper => self.focus_docked_helper_pane(window, cx),
        }
    }

    /// Schedules `role`'s terminal pane to receive GPUI focus on the next `render` pass.
    pub(super) fn schedule_pane_focus(&mut self, role: TerminalPaneRole, cx: &mut Context<Self>) {
        match role {
            TerminalPaneRole::Center => {
                self.pending_terminal_focus = true;
                self.pending_helper_focus = false;
            }
            TerminalPaneRole::Helper => {
                self.pending_helper_focus = true;
                self.pending_terminal_focus = false;
            }
        }
        cx.notify();
    }

    /// Focuses `role`'s terminal pane via its native GPUI `FocusHandle`, dismisses non-terminal overlays, and stops event propagation.
    pub(super) fn focus_pane_from_pointer(
        &mut self,
        role: TerminalPaneRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_pane(role, window, cx);
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.tickets.dismiss_runbook_popover();
        cx.stop_propagation();
    }

    /// Queries whether `role`'s bound Session terminal currently has mouse tracking enabled, recording any backend error.
    pub(crate) fn query_pane_mouse_tracking(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session_id) = self.pane_session_id(role) else {
            return false;
        };
        match self.runtime.session_mouse_tracking_enabled(session_id) {
            Ok(enabled) => enabled,
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
                false
            }
        }
    }

    /// Forwards a mouse button press to `role`'s TUI terminal and records the button only when reporting succeeds.
    pub(super) fn forward_pane_mouse_press(
        &mut self,
        role: TerminalPaneRole,
        session_id: SessionId,
        button: TerminalMouseButton,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        self.pane_entity(role)
            .update(cx, |pane, _| pane.selection.clear());
        if self.dispatch_pane_mouse_event(
            role,
            TerminalMouseAction::Press,
            Some(button),
            event.modifiers,
            event.position,
            true,
            false,
            cx,
        ) {
            self.pane_entity(role).update(cx, |pane, _| {
                pane.selection.begin_reported_button(session_id, button);
            });
        }
        cx.notify();
    }

    /// Arms one timer for `role`'s next pending report's frame boundary, if a report waits and none is armed.
    pub(super) fn arm_mouse_flush(&mut self, role: TerminalPaneRole, cx: &mut Context<Self>) {
        let flush_at_ms = {
            let pane = self.pane_entity(role).read(cx);
            if pane.mouse_flush_task.is_some() {
                return;
            }
            let Some(flush_at_ms) = pane.mouse_reports.next_flush_ms() else {
                return;
            };
            flush_at_ms
        };
        let sleep_ms = flush_at_ms.saturating_sub(self.elapsed_ms());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(sleep_ms))
                .await;
            if let Err(err) = this.update(cx, |shell, cx| {
                shell
                    .pane_entity(role)
                    .update(cx, |pane, _| pane.mouse_flush_task = None);
                shell.flush_mouse_reports(role, true, cx);
            }) {
                eprintln!("owo-mux dropped held-back mouse reports after the shell closed: {err}");
            }
        });
        self.pane_entity(role)
            .update(cx, |pane, _| pane.mouse_flush_task = Some(task));
    }

    /// Drains modern macOS AppKit drag-hover transitions, materialized file drops, and errors from `terminal_drop_bridge`.
    pub(super) fn drain_native_file_drops(&mut self, cx: &mut Context<Self>) {
        let (hover_target, dropped_batches, errors) = self.terminal_drop_bridge.drain_events();
        if self.native_drag_hover_target != hover_target {
            let prev = self.native_drag_hover_target;
            self.native_drag_hover_target = hover_target;
            let mut mask = PanelDirtyMask::NONE;
            if prev == Some(macos_window::TerminalDropTarget::CenterTerminal)
                || hover_target == Some(macos_window::TerminalDropTarget::CenterTerminal)
            {
                mask = mask.union(PanelDirtyMask::TERMINAL);
            }
            if prev == Some(macos_window::TerminalDropTarget::HelperTerminal)
                || hover_target == Some(macos_window::TerminalDropTarget::HelperTerminal)
            {
                mask = mask.union(PanelDirtyMask::RIGHT_DRAWER);
            }
            if !mask.is_empty() {
                self.notify_panels(mask, cx);
            }
        }
        for err in errors {
            let sid = self.runtime.controller().active_session_id();
            record_drop_error(
                &mut self.last_error,
                &mut self.last_toasted_error,
                "dnd.native_drop",
                sid,
                None,
                err,
            );
            self.notify_panels(
                PanelDirtyMask::TERMINAL.union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
        if !dropped_batches.is_empty() {
            cx.spawn(async move |_this, cx| {
                let _ = cx.update(|cx| cx.activate(true));
            })
            .detach();
        }
        for (target, paths) in dropped_batches {
            self.handle_terminal_file_drop_paths(target, paths, true, cx);
        }
    }

    /// Shared local/remote file-drop delivery used by the native AppKit `TerminalDropBridge`
    /// (`public.file-url`, `NSFilePromiseReceiver`, dragged images) and `Cmd+V` clipboard paste.
    pub(super) fn handle_terminal_file_drop_paths(
        &mut self,
        target: macos_window::TerminalDropTarget,
        dropped_paths: Vec<PathBuf>,
        request_terminal_focus: bool,
        cx: &mut Context<Self>,
    ) {
        self.buddy_picker = None;
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            self.pane_entity(role).update(cx, |pane, _| {
                pane.selection.end_drag();
                pane.selection.dismiss_context_menu();
            });
        }

        let (target_session_id, mut panel_mask) = match target {
            macos_window::TerminalDropTarget::CenterTerminal => {
                if dropped_paths.is_empty() || !self.center_webview.is_terminal() {
                    let reason = if dropped_paths.is_empty() {
                        "empty_path_list"
                    } else {
                        "center_not_terminal"
                    };
                    let mut fields = serde_json::Map::new();
                    fields.insert("target".into(), serde_json::Value::String("center".into()));
                    fields.insert("reason".into(), serde_json::Value::String(reason.into()));
                    fields.insert(
                        "path_count".into(),
                        serde_json::Value::from(dropped_paths.len()),
                    );
                    owo_mux_core::log_structured(
                        owo_mux_core::LogLevel::Debug,
                        "mux::dnd",
                        "dnd.drop_skip",
                        None,
                        fields,
                    );
                    self.notify_panels(PanelDirtyMask::TERMINAL, cx);
                    return;
                }
                let Some(session_id) = self.runtime.controller().active_session_id() else {
                    let mut fields = serde_json::Map::new();
                    fields.insert("target".into(), serde_json::Value::String("center".into()));
                    fields.insert(
                        "reason".into(),
                        serde_json::Value::String("no_active_session".into()),
                    );
                    owo_mux_core::log_structured(
                        owo_mux_core::LogLevel::Debug,
                        "mux::dnd",
                        "dnd.drop_skip",
                        None,
                        fields,
                    );
                    self.notify_panels(PanelDirtyMask::TERMINAL, cx);
                    return;
                };
                (
                    session_id,
                    PanelDirtyMask::TERMINAL.union(PanelDirtyMask::RIGHT_DRAWER),
                )
            }
            macos_window::TerminalDropTarget::HelperTerminal => {
                if dropped_paths.is_empty() || !self.is_docked_helper_visible() {
                    let reason = if dropped_paths.is_empty() {
                        "empty_path_list"
                    } else {
                        "helper_not_visible"
                    };
                    let mut fields = serde_json::Map::new();
                    fields.insert("target".into(), serde_json::Value::String("helper".into()));
                    fields.insert("reason".into(), serde_json::Value::String(reason.into()));
                    fields.insert(
                        "path_count".into(),
                        serde_json::Value::from(dropped_paths.len()),
                    );
                    owo_mux_core::log_structured(
                        owo_mux_core::LogLevel::Debug,
                        "mux::dnd",
                        "dnd.drop_skip",
                        None,
                        fields,
                    );
                    self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    return;
                }
                let Some(helper_id) = self.runtime.controller().helper_session_id() else {
                    let mut fields = serde_json::Map::new();
                    fields.insert("target".into(), serde_json::Value::String("helper".into()));
                    fields.insert(
                        "reason".into(),
                        serde_json::Value::String("no_active_helper_session".into()),
                    );
                    owo_mux_core::log_structured(
                        owo_mux_core::LogLevel::Debug,
                        "mux::dnd",
                        "dnd.drop_skip",
                        None,
                        fields,
                    );
                    self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    return;
                };
                (
                    helper_id,
                    PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::TERMINAL),
                )
            }
        };

        let Some(host_snapshot) = self
            .runtime
            .controller()
            .session(target_session_id)
            .filter(|session| session.external_app.is_none() && !session.is_webview())
            .and_then(|session| {
                self.runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|host| host.id == session.host_id)
            })
            .cloned()
        else {
            let mut fields = serde_json::Map::new();
            fields.insert(
                "reason".into(),
                serde_json::Value::String("target_non_terminal_or_missing_host".into()),
            );
            owo_mux_core::log_structured(
                owo_mux_core::LogLevel::Debug,
                "mux::dnd",
                "dnd.drop_skip",
                Some(target_session_id),
                fields,
            );
            self.notify_panels(panel_mask, cx);
            return;
        };

        let mut dnd_fields = serde_json::Map::new();
        dnd_fields.insert(
            "target".into(),
            serde_json::Value::String(
                match target {
                    macos_window::TerminalDropTarget::CenterTerminal => "center",
                    macos_window::TerminalDropTarget::HelperTerminal => "helper",
                }
                .into(),
            ),
        );
        dnd_fields.insert(
            "path_count".into(),
            serde_json::Value::from(dropped_paths.len()),
        );
        dnd_fields.insert(
            "host_kind".into(),
            serde_json::Value::String(
                match host_snapshot.kind {
                    HostKind::Local => "local",
                    HostKind::RemoteSsh { .. } => "remote_ssh",
                }
                .into(),
            ),
        );
        owo_mux_core::log_structured(
            owo_mux_core::LogLevel::Info,
            "mux::dnd",
            "dnd.drop_dispatched",
            Some(target_session_id),
            dnd_fields,
        );

        if request_terminal_focus {
            match target {
                macos_window::TerminalDropTarget::CenterTerminal => {
                    self.pending_terminal_focus = true;
                    self.pending_helper_focus = false;
                }
                macos_window::TerminalDropTarget::HelperTerminal => {
                    self.pending_helper_focus = true;
                    self.pending_terminal_focus = false;
                }
            }
            panel_mask = panel_mask.union(PanelDirtyMask::SHELL_CHROME);
        }
        self.last_error = None;
        self.last_toasted_error = None;

        match host_snapshot.kind {
            HostKind::Local => match format_dropped_paths(&dropped_paths) {
                Ok(formatted) => {
                    self.deliver_dropped_paste_to_session(target_session_id, &formatted, true, cx);
                    self.notify_panels(panel_mask.union(PanelDirtyMask::SHELL_CHROME), cx);
                }
                Err(err) => {
                    record_drop_error(
                        &mut self.last_error,
                        &mut self.last_toasted_error,
                        "dnd.local_format",
                        Some(target_session_id),
                        Some(host_snapshot.id.as_str()),
                        err.to_string(),
                    );
                    self.notify_panels(panel_mask.union(PanelDirtyMask::SHELL_CHROME), cx);
                }
            },
            HostKind::RemoteSsh { alias } => {
                let drop_seq = self.next_file_drop_sequence;
                let Some(next_seq) = self.next_file_drop_sequence.checked_add(1) else {
                    record_drop_error(
                        &mut self.last_error,
                        &mut self.last_toasted_error,
                        "dnd.remote_stage",
                        Some(target_session_id),
                        Some(host_snapshot.id.as_str()),
                        CoreError::ArithmeticOverflow.to_string(),
                    );
                    self.notify_panels(panel_mask.union(PanelDirtyMask::SHELL_CHROME), cx);
                    return;
                };
                self.next_file_drop_sequence = next_seq;
                let drop_id = next_drop_id(drop_seq);
                let host_label = host_snapshot.id.as_str().to_string();
                let host_label_for_log = host_label.clone();
                let remote_config = self.remote_host_configs.get(&host_snapshot.id).cloned();

                self.in_flight_remote_drops
                    .insert(drop_seq, host_label.clone());
                self.notify_panels(panel_mask.union(PanelDirtyMask::TERMINAL), cx);

                cx.spawn(async move |this, cx| {
                    let staging_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                        let result = stage_dropped_paths_to_remote(
                            &dropped_paths,
                            &alias,
                            &host_label,
                            remote_config.as_ref(),
                            &drop_id,
                        );
                        if let Ok(cache_dir) = default_drop_cache_dir() {
                            cleanup_materialized_drop_paths(&dropped_paths, &cache_dir);
                        }
                        result
                    })
                    .await;

                    let _ = this.update(cx, |shell, cx| {
                        shell.in_flight_remote_drops.remove(&drop_seq);
                        let target_panel_mask = match target {
                            macos_window::TerminalDropTarget::CenterTerminal => {
                                PanelDirtyMask::TERMINAL
                            }
                            macos_window::TerminalDropTarget::HelperTerminal => {
                                PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::TERMINAL)
                            }
                        };
                        match staging_result {
                            Ok(staged) => {
                                let ok = shell.deliver_dropped_paste_to_session(
                                    target_session_id,
                                    &staged.formatted_paste,
                                    false,
                                    cx,
                                );
                                let mask = if ok {
                                    target_panel_mask
                                } else {
                                    target_panel_mask.union(PanelDirtyMask::SHELL_CHROME)
                                };
                                shell.notify_panels(mask, cx);
                            }
                            Err(err) => {
                                record_drop_error(
                                    &mut shell.last_error,
                                    &mut shell.last_toasted_error,
                                    "dnd.remote_stage",
                                    Some(target_session_id),
                                    Some(&host_label_for_log),
                                    err.to_string(),
                                );
                                shell.notify_panels(
                                    target_panel_mask.union(PanelDirtyMask::SHELL_CHROME),
                                    cx,
                                );
                            }
                        }
                    });
                })
                .detach();
            }
        }
    }

    /// Pastes formatted dropped paths into `target_session_id`, surfacing all delivery errors
    /// (including `UnknownSession`) via `last_error` and preserving text selections in other Sessions.
    pub(super) fn deliver_dropped_paste_to_session(
        &mut self,
        target_session_id: SessionId,
        formatted_paths: &str,
        clear_error_on_success: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        let ok = deliver_dropped_paste_in_runtime(
            &mut self.runtime,
            target_session_id,
            formatted_paths,
            clear_error_on_success,
            &mut self.last_error,
            &mut self.last_toasted_error,
        );
        if ok {
            if self.runtime.controller().active_session_id() == Some(target_session_id) {
                self.center_terminal_pane.update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.selection.clear();
                });
            }
            if self.runtime.controller().helper_session_id() == Some(target_session_id) {
                self.helper_terminal_pane.update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.selection.clear();
                });
            }
        }
        ok
    }

    /// Dispatches keyboard events to the open Command Palette modal, inline Session rename, `Cmd` shortcuts, the open Dispatch launcher (`Enter`/`Esc`), or raw active PTY input.
    pub(super) fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_room_join.is_some() {
            self.transcripts_panel.cmd_o_detector.reset();
            self.handle_room_join_key_down(event, window, cx);
            return;
        }
        if self.command_palette.is_some() {
            self.transcripts_panel.cmd_o_detector.reset();
            self.handle_command_palette_key_down(event, window, cx);
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;

        if handle_sidebar_drag_escape_key(
            &mut self.sidebar_drag,
            keystroke.key.as_str(),
            to_key_modifiers(modifiers),
        ) {
            cx.stop_propagation();
            self.notify_panels(
                PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
            return;
        }

        let effective_sidebar_mode =
            self.effective_sidebar_mode_for_viewport(f32::from(window.viewport_size().width));
        if let Some(rename) = self.sidebar_rename.as_mut() {
            let controller = self.runtime.controller();
            let target_exists = match rename.target() {
                SidebarRenameTarget::Session(session_id) => {
                    controller.session(*session_id).is_some()
                }
                SidebarRenameTarget::Folder(folder_id) => controller.folder(folder_id).is_some(),
            };
            let rename_still_valid = effective_sidebar_mode == SidebarMode::Expanded
                && controller.is_panel_visible(PanelSlot::Sidebar)
                && target_exists;
            if !rename_still_valid {
                self.sidebar_rename = None;
            } else {
                self.transcripts_panel.cmd_o_detector.reset();
                if modifiers.platform {
                    if is_refresh_all_shortcut(
                        keystroke.key.as_str(),
                        KeyModifiers {
                            control: modifiers.control,
                            alt: modifiers.alt,
                            shift: modifiers.shift,
                            platform: modifiers.platform,
                        },
                    ) {
                        self.refresh_all_and_redraw_terminal(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if !modifiers.control && !modifiers.alt && !modifiers.shift {
                        match keystroke.key.as_str() {
                            "a" => {
                                rename.select_all();
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "c" => {
                                self.clipboard_writer.write(rename.draft().to_string());
                                cx.stop_propagation();
                            }
                            "x" => {
                                self.clipboard_writer.write(rename.draft().to_string());
                                rename.select_all();
                                rename.backspace();
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "v" => {
                                self.clipboard_writer.flush();
                                if let Some(text) =
                                    cx.read_from_clipboard().and_then(|item| item.text())
                                {
                                    rename.insert_text(&text);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }
                            _ => {}
                        }
                    }
                    return;
                }

                let outcome = rename.handle_key(
                    keystroke.key.as_str(),
                    keystroke.key_char.as_deref(),
                    modifiers.control,
                    modifiers.alt,
                );
                cx.stop_propagation();
                self.apply_inline_rename_outcome(outcome, window, cx);
                return;
            }
        }

        let has_live_buddy_picker = self.buddy_picker.as_ref().is_some_and(|picker| {
            let controller = self.runtime.controller();
            controller.is_panel_visible(PanelSlot::Sidebar)
                && controller.session(picker.session_id).is_some()
        });
        if has_live_buddy_picker {
            match handle_buddy_picker_key(
                &mut self.buddy_picker,
                keystroke.key.as_str(),
                KeyModifiers {
                    control: modifiers.control,
                    alt: modifiers.alt,
                    shift: modifiers.shift,
                    platform: modifiers.platform,
                },
            ) {
                BuddyPickerKeyOutcome::Dismissed => {
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                BuddyPickerKeyOutcome::Consumed => {
                    cx.stop_propagation();
                    return;
                }
                BuddyPickerKeyOutcome::PassThrough => {}
            }
        } else if self.buddy_picker.take().is_some() {
            cx.notify();
        }

        if self.tickets.has_open_runbook_popover() {
            match route_floating_picker_key(
                true,
                keystroke.key.as_str(),
                to_key_modifiers(modifiers),
            ) {
                BuddyPickerKeyOutcome::Dismissed => {
                    self.tickets.dismiss_runbook_popover();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                BuddyPickerKeyOutcome::Consumed => {
                    cx.stop_propagation();
                    return;
                }
                BuddyPickerKeyOutcome::PassThrough => {}
            }
        }

        if self.sidebar_context_menu.is_some()
            && !modifiers.platform
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && keystroke.key.as_str() == "escape"
        {
            self.sidebar_context_menu = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.open_terminal_context_menu(cx).is_some()
            && !modifiers.platform
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && keystroke.key.as_str() == "escape"
        {
            let _ = self.dismiss_all_terminal_context_menus(cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let dispatch_launcher_open = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
            && self.tickets.has_open_dispatch_launcher();

        if self.app_settings.debug_mode
            && !modifiers.platform
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && keystroke.key.eq_ignore_ascii_case("f3")
        {
            self.toggle_debug_hud(cx);
            cx.stop_propagation();
            return;
        }

        match self.transcripts_panel.cmd_o_detector.record_key_down(
            keystroke.key.as_str(),
            to_key_modifiers(modifiers),
            event.is_held,
            self.elapsed_ms(),
        ) {
            CmdODoubleTapOutcome::Triggered => {
                self.trigger_cmd_o_dictation(window, cx);
                cx.stop_propagation();
                return;
            }
            CmdODoubleTapOutcome::FirstTapArmed => {
                cx.stop_propagation();
                return;
            }
            CmdODoubleTapOutcome::Ignored => {}
        }

        if modifiers.platform {
            if self.handle_command_shortcut(
                keystroke.key.as_str(),
                modifiers.control,
                modifiers.alt,
                modifiers.shift,
                window,
                cx,
            ) {
                cx.stop_propagation();
            } else if !dispatch_launcher_open
                && !has_live_buddy_picker
                && !self.has_open_overlay(cx)
            {
                let input = TerminalKeyInput {
                    key: keystroke.key.clone(),
                    key_char: keystroke.key_char.clone(),
                    modifiers: to_key_modifiers(modifiers),
                };
                if encode_primary_screen_cmd_shortcut(&input, false).is_some() {
                    self.send_terminal_key_input(&input, cx);
                }
            }
            return;
        }

        if dispatch_launcher_open {
            if !modifiers.control && !modifiers.alt && !modifiers.shift {
                match keystroke.key.as_str() {
                    "enter" => {
                        self.confirm_ticket_dispatch(window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "escape" => {
                        self.cancel_ticket_dispatch(cx);
                        cx.stop_propagation();
                        return;
                    }
                    _ => {
                        // Prevent stray unmodified keys from typing blindly into the terminal while confirming Dispatch.
                        cx.stop_propagation();
                        return;
                    }
                }
            }
            return;
        }

        let focused_role = self.focused_terminal_role(cx);
        let key_modifiers = to_key_modifiers(modifiers);
        let key_kind = classify_input_key_kind(keystroke.key.as_str(), key_modifiers);
        let (pane_focus_handle, has_marked_text) = {
            let pane = self.pane_entity(focused_role).read(cx);
            (pane.focus_handle(), pane.has_ime_marked_text())
        };
        let pane_is_focused = pane_focus_handle.is_focused(window);
        let has_open_overlay = self.has_open_overlay(cx);
        let ime_handler_active = pane_is_focused && !has_open_overlay;
        let focused_pane_label = if pane_is_focused {
            pane_role_log_label(focused_role)
        } else if self.focus_handle.is_focused(window) {
            "shell_root"
        } else {
            "none"
        };

        if has_marked_text && ime_handler_active {
            // Active macOS IME / dead-key / press-and-hold composition owns this keystroke;
            // leave propagation un-stopped so AppKit `inputContext` drives composition cleanly.
            owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
                source: "input.key_down",
                focused_pane: focused_pane_label,
                key_kind,
                ime_active: true,
                handled: false,
                drop_reason: Some("ime_marked_composition"),
            });
            return;
        }
        let kitty_flags = self
            .pane_session_id(focused_role)
            .and_then(|sid| self.runtime.terminal(sid))
            .and_then(|term| term.kitty_keyboard_flags().ok())
            .unwrap_or(0);
        match resolve_terminal_key_ime_route(
            keystroke.key.as_str(),
            key_modifiers,
            self.app_settings.terminal.macos_option_as_alt,
            kitty_flags,
            pane_is_focused,
            has_open_overlay,
        ) {
            TerminalKeyImeRoute::DelegateToIme => {
                owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
                    source: "input.key_down",
                    focused_pane: focused_pane_label,
                    key_kind,
                    ime_active: true,
                    handled: false,
                    drop_reason: Some("delegated_to_ime"),
                });
                return;
            }
            TerminalKeyImeRoute::RestorePaneFocusAndSendDirectly => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Warn,
                    "input.focus_recover",
                    self.pane_session_id(focused_role),
                    None,
                    "restored unfocused TerminalPane focus on key_down",
                );
                self.focus_pane(focused_role, window, cx);
                owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
                    source: "input.key_down",
                    focused_pane: focused_pane_label,
                    key_kind,
                    ime_active: false,
                    handled: true,
                    drop_reason: Some("reasserted_pane_focus"),
                });
            }
            TerminalKeyImeRoute::SendDirectly => {}
        }

        let input = TerminalKeyInput {
            key: keystroke.key.clone(),
            key_char: keystroke.key_char.clone(),
            modifiers: key_modifiers,
        };
        let action = if event.is_held {
            TerminalKeyAction::Repeat
        } else {
            TerminalKeyAction::Press
        };
        owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
            source: "input.key_down",
            focused_pane: focused_pane_label,
            key_kind,
            ime_active: ime_handler_active,
            handled: true,
            drop_reason: if !pane_is_focused {
                Some("fallback_direct_key_down")
            } else {
                None
            },
        });
        self.send_terminal_key_event(&TerminalKeyEvent::from_input(input).with_action(action), cx);
    }

    /// Forwards key-release events to the focused terminal PTY when Kitty Keyboard Protocol `REPORT_EVENTS` is active.
    pub(super) fn handle_key_up(
        &mut self,
        event: &KeyUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.command_palette.is_some()
            || self.sidebar_rename.is_some()
            || self.buddy_picker.is_some()
            || self.has_open_overlay(cx)
            || event.keystroke.modifiers.platform
        {
            return;
        }
        let role = self.focused_terminal_role(cx);
        if self.pane_entity(role).read(cx).has_ime_marked_text() {
            return;
        }
        let Some(session_id) = self.pane_session_id(role) else {
            return;
        };
        let report_events = self
            .runtime
            .terminal(session_id)
            .and_then(|term| term.kitty_keyboard_flags().ok())
            .is_some_and(|flags| (flags & KITTY_FLAG_REPORT_EVENTS) != 0);
        if !report_events {
            return;
        }
        let key_event = TerminalKeyEvent::from_input(TerminalKeyInput {
            key: event.keystroke.key.clone(),
            key_char: event.keystroke.key_char.clone(),
            modifiers: to_key_modifiers(event.keystroke.modifiers),
        })
        .with_action(TerminalKeyAction::Release);
        match self
            .runtime
            .send_key_event_to_session(session_id, &key_event)
        {
            Ok(written) if written > 0 => {
                cx.stop_propagation();
            }
            Ok(_) => {}
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Commits text delivered by GPUI `EntityInputHandler::replace_text_in_range` (normal typing, CJK IME, dead keys,
    /// and macOS press-and-hold accents) directly to `role`'s bound terminal PTY.
    pub(crate) fn commit_pane_ime_text(
        &mut self,
        role: TerminalPaneRole,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            return;
        }
        if role == TerminalPaneRole::Helper && !self.is_docked_helper_visible() {
            return;
        }
        let Some(session_id) = self.pane_session_id(role) else {
            owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
                source: "input.ime_commit",
                focused_pane: pane_role_log_label(role),
                key_kind: owo_mux_core::InputKeyKind::ImeCommit,
                ime_active: true,
                handled: false,
                drop_reason: Some("no_bound_session"),
            });
            return;
        };
        let now_ms = self.elapsed_ms();
        self.runtime.set_timestamp_ms(now_ms);
        match self.runtime.send_raw_input(session_id, text.as_bytes()) {
            Ok(()) => {
                owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
                    source: "input.ime_commit",
                    focused_pane: pane_role_log_label(role),
                    key_kind: owo_mux_core::InputKeyKind::ImeCommit,
                    ime_active: true,
                    handled: true,
                    drop_reason: None,
                });
                let cleared_error = self.last_error.take().is_some();
                let cleared_selection = self.pane_entity(role).update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.selection.clear()
                });
                let blink_changed = self.reset_pane_cursor_blink_solid(role, now_ms, cx);
                let cursor_hidden_changed = if role == TerminalPaneRole::Center
                    && self.app_settings.terminal.mouse_hide_while_typing
                    && !self.mouse_hidden_while_typing
                {
                    self.mouse_hidden_while_typing = true;
                    true
                } else {
                    false
                };
                if role == TerminalPaneRole::Center {
                    self.sync_terminal_bridge(now_ms);
                }
                self.reschedule_deadline_timer_if_sooner(cx);
                if cleared_error || cleared_selection {
                    cx.notify();
                } else if blink_changed || cursor_hidden_changed {
                    self.notify_panels(role.dirty_mask(), cx);
                }
            }
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Clears scrollback / redraws the prompt on `role`'s bound terminal (`Cmd+K`).
    pub(super) fn clear_pane_scrollback(&mut self, role: TerminalPaneRole, cx: &mut Context<Self>) {
        let Some(session_id) = self.pane_session_id(role) else {
            return;
        };
        let now_ms = self.elapsed_ms();
        self.runtime.set_timestamp_ms(now_ms);
        let _ = self
            .runtime
            .scroll_session_viewport(session_id, TerminalScroll::Bottom);
        match self.runtime.send_raw_input(session_id, &[0x0c]) {
            Ok(()) => {
                self.last_error = None;
                self.pane_entity(role).update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.selection.clear();
                    pane.scroll.reset();
                });
                self.notify_panels(role.dirty_mask(), cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Writes a validated terminal keyboard input (`Press`) to the focused `TerminalPane`.
    pub(super) fn send_terminal_key_input(
        &mut self,
        input: &TerminalKeyInput,
        cx: &mut Context<Self>,
    ) {
        self.send_terminal_key_event(&TerminalKeyEvent::from_input(input.clone()), cx);
    }

    /// Writes a validated terminal keyboard event (`Press`/`Repeat`/`Release`) to the focused `TerminalPane` (`Helper` or `Center`), clearing selection and refreshing timers (`RULE-027`).
    pub(super) fn send_terminal_key_event(
        &mut self,
        event: &TerminalKeyEvent,
        cx: &mut Context<Self>,
    ) {
        let now_ms = self.elapsed_ms();
        self.runtime.set_timestamp_ms(now_ms);
        if self.focused_terminal_role(cx) == TerminalPaneRole::Helper {
            let Some(helper_id) = self.pane_session_id(TerminalPaneRole::Helper) else {
                return;
            };
            match self.runtime.send_key_event_to_session(helper_id, event) {
                Ok(written) if written > 0 => {
                    let cleared_error = self.last_error.take().is_some();
                    let cleared_selection = self.helper_terminal_pane.update(cx, |pane, _| {
                        pane.snapshot_dirty = true;
                        pane.selection.clear()
                    });
                    let _ =
                        self.reset_pane_cursor_blink_solid(TerminalPaneRole::Helper, now_ms, cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                    cx.stop_propagation();
                    if cleared_error || cleared_selection {
                        cx.notify();
                    } else {
                        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    self.set_last_error("cockpit.terminal_input", err.to_string());
                    cx.notify();
                }
            }
            return;
        }
        let title_before = self
            .runtime
            .controller()
            .active_session_id()
            .and_then(|id| self.runtime.controller().session(id))
            .map(|session| session.title.clone());
        let send_result = match self.runtime.controller().active_session_id() {
            Some(active_id) => self
                .runtime
                .send_key_event_to_session(active_id, event)
                .map(|written| written > 0),
            None => Ok(false),
        };
        match send_result {
            Ok(true) => {
                let title_changed = self
                    .runtime
                    .controller()
                    .active_session_id()
                    .and_then(|id| self.runtime.controller().session(id))
                    .map(|session| session.title.as_str())
                    != title_before.as_deref();
                if title_changed {
                    self.persist_sessions_now();
                }
                let cleared_error = self.last_error.take().is_some();
                let cleared_selection = self.center_terminal_pane.update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.selection.clear()
                });
                let blink_changed =
                    self.reset_pane_cursor_blink_solid(TerminalPaneRole::Center, now_ms, cx);
                let cursor_hidden_changed = if self.app_settings.terminal.mouse_hide_while_typing
                    && !self.mouse_hidden_while_typing
                {
                    self.mouse_hidden_while_typing = true;
                    true
                } else {
                    false
                };
                self.sync_terminal_bridge(now_ms);
                self.reschedule_deadline_timer_if_sooner(cx);
                cx.stop_propagation();
                if cleared_error || cleared_selection || title_changed {
                    cx.notify();
                } else if blink_changed || cursor_hidden_changed {
                    self.notify_panels(PanelDirtyMask::TERMINAL, cx);
                }
            }
            Ok(false) => {}
            Err(err) => {
                self.set_last_error("cockpit.terminal_input", err.to_string());
                cx.notify();
            }
        }
    }

    /// Executes `Edit -> Select All` from the macOS menu bar when a terminal target is active.
    pub(crate) fn menu_edit_select_all(&mut self, cx: &mut Context<Self>) {
        if self.should_route_edit_shortcut_to_webview(cx) {
            return;
        }
        let role = self.focused_terminal_role(cx);
        self.select_all_pane_text(role, cx);
    }

    /// Executes `Edit -> Copy` from the macOS menu bar when a terminal target is active.
    pub(crate) fn menu_edit_copy(&mut self, cx: &mut Context<Self>) {
        if self.should_route_edit_shortcut_to_webview(cx) {
            return;
        }
        let closed_menu = self.dismiss_all_terminal_context_menus(cx);
        let role = self.focused_terminal_role(cx);
        self.copy_selected_pane_text(role, cx);
        if closed_menu {
            cx.notify();
        }
    }

    /// Executes `Edit -> Cut` from the macOS menu bar when a terminal target is active.
    pub(crate) fn menu_edit_cut(&mut self, cx: &mut Context<Self>) {
        if self.should_route_edit_shortcut_to_webview(cx) {
            return;
        }
        self.cut_selected_terminal_text(cx);
    }

    /// Executes `Edit -> Paste` from the macOS menu bar when a terminal target is active.
    pub fn menu_edit_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.center_webview.is_terminal() && !self.is_docked_helper_focused_in_window(window, cx)
        {
            return;
        }
        self.paste_clipboard_to_active(window, cx);
    }

    /// Executes cockpit `Cmd+<key>` shortcuts, leaving `Cmd+Ctrl+<key>` untouched for macOS/window-manager bindings; returns `true` if handled.
    pub(super) fn handle_command_shortcut(
        &mut self,
        key: &str,
        control: bool,
        alt: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if control {
            return false;
        }

        if is_toggle_sidebar_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_sidebar_condensed(window, cx);
            return true;
        }

        if let Some(direction) = resolve_session_switch_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.switch_session_by_direction(direction, window, cx);
            return true;
        }

        if resolve_ambient_toggle_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_ambient_sliver(window, cx);
            return true;
        }

        if is_copy_as_markdown_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            let closed_menu = self.dismiss_all_terminal_context_menus(cx);
            let role = self.focused_terminal_role(cx);
            self.copy_selected_pane_text_as_markdown(role, cx);
            if closed_menu {
                cx.notify();
            }
            return true;
        }

        if is_copy_visible_screen_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            let closed_menu = self.dismiss_all_terminal_context_menus(cx);
            let role = self.focused_terminal_role(cx);
            self.copy_visible_or_selected_pane_text(role, cx);
            if closed_menu {
                cx.notify();
            }
            return true;
        }

        if is_refresh_all_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.refresh_all_and_redraw_terminal(cx);
            return true;
        }

        if let Some(zoom) = resolve_terminal_zoom_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            match zoom {
                TerminalZoomShortcut::ZoomIn => self.zoom_in_terminal_font(Some(window), cx),
                TerminalZoomShortcut::ZoomOut => self.zoom_out_terminal_font(Some(window), cx),
                TerminalZoomShortcut::Reset => self.reset_terminal_font_size(Some(window), cx),
            }
            return true;
        }

        if is_toggle_system_monitor_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_system_monitor(window, cx);
            return true;
        }

        if is_paste_plain_text_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            if !self.center_webview.is_terminal()
                && !self.is_docked_helper_focused_in_window(window, cx)
            {
                return false;
            }
            let role = self.focused_terminal_role(cx);
            self.paste_clipboard_to_pane_with_mode(role, true, window, cx);
            return true;
        }

        if is_toggle_session_tracker_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_session_tracker(window, cx);
            return true;
        }

        if is_toggle_borderless_fullscreen_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_borderless_full_screen(window, cx);
            return true;
        }

        if shift && !alt {
            if key.eq_ignore_ascii_case("t") {
                self.toggle_tickets_panel(window, cx);
                return true;
            }
            if key.eq_ignore_ascii_case("a") {
                self.toggle_artifact_panel(window, cx);
                return true;
            }
            if self.app_settings.debug_mode && key.eq_ignore_ascii_case("d") {
                self.toggle_debug_hud(cx);
                return true;
            }
        }

        if let Some(shortcut) = resolve_plain_command_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            if should_defer_plain_command_shortcut_to_webview(
                shortcut,
                self.center_webview.is_terminal(),
                self.is_docked_helper_focused_in_window(window, cx),
            ) {
                return false;
            }
            match shortcut {
                PlainCommandShortcut::NewSession => self.spawn_new_session(window, cx),
                PlainCommandShortcut::CloseSession => match resolve_cmd_w_target(
                    self.center_webview.active_view(),
                    self.runtime.controller().active_session_id(),
                ) {
                    CmdWTarget::CloseCenterStageTab => {
                        self.close_active_center_stage_tab(window, cx);
                    }
                    CmdWTarget::CloseSession(active_id) => {
                        self.close_session_by_id(active_id, window, cx);
                    }
                    CmdWTarget::None => {}
                },
                PlainCommandShortcut::CyclePanelLayout => {
                    self.cycle_panel_layout_panels(window, cx);
                }
                PlainCommandShortcut::ClearScrollback => {
                    let role = self.focused_terminal_role(cx);
                    self.clear_pane_scrollback(role, cx);
                }
                PlainCommandShortcut::SelectAll => {
                    let role = self.focused_terminal_role(cx);
                    self.select_all_pane_text(role, cx);
                }
                PlainCommandShortcut::Copy => {
                    let closed_menu = self.dismiss_all_terminal_context_menus(cx);
                    let role = self.focused_terminal_role(cx);
                    self.copy_selected_pane_text(role, cx);
                    if closed_menu {
                        cx.notify();
                    }
                }
                PlainCommandShortcut::Cut => self.cut_selected_terminal_text(cx),
                PlainCommandShortcut::Paste => self.paste_clipboard_to_active(window, cx),
            }
            return true;
        }

        false
    }

    /// Pastes `text` into whichever terminal pane (`Center` or `Helper`) currently holds focus via bracketed paste.
    pub(super) fn paste_text_to_active(&mut self, text: &str, cx: &mut Context<Self>) {
        let role = self.focused_terminal_role(cx);
        self.paste_text_to_pane(role, text, cx);
    }
}
