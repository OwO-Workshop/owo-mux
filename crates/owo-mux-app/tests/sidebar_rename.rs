use owo_mux_app::{
    InlineRenameOutcome, InlineSessionRename, InlineSidebarRename, InlineSidebarRenameOutcome,
    MAX_FOLDER_NAME_CHARS, MAX_SESSION_TITLE_CHARS, SidebarRenameTarget,
};
use owo_mux_core::SessionId;

#[test]
fn inline_rename_starts_selected_and_typing_replaces_existing_title() {
    let session_id = SessionId::new(4);
    let mut rename = InlineSessionRename::new(session_id, "zsh #1");
    assert_eq!(rename.session_id(), session_id);
    assert_eq!(rename.draft(), "zsh #1");
    assert!(rename.is_all_selected());

    rename.insert_text("API");
    assert!(!rename.is_all_selected());
    assert_eq!(rename.draft(), "API");
    assert_eq!(rename.cursor_char_index(), 3);

    rename.insert_text(" Server");
    assert_eq!(rename.draft(), "API Server");
    assert_eq!(
        rename.commit(),
        InlineRenameOutcome::Commit(session_id, "API Server".into())
    );
}

#[test]
fn inline_rename_supports_cursor_navigation_backspace_delete_and_unicode() {
    let session_id = SessionId::new(2);
    let mut rename = InlineSessionRename::new(session_id, "café");

    rename.move_right();
    assert!(!rename.is_all_selected());
    assert_eq!(rename.cursor_char_index(), 4);

    rename.backspace();
    assert_eq!(rename.draft(), "caf");
    assert_eq!(rename.cursor_char_index(), 3);

    rename.move_left();
    assert_eq!(rename.cursor_char_index(), 2);
    rename.insert_text("é");
    assert_eq!(rename.draft(), "caéf");
    assert_eq!(rename.cursor_char_index(), 3);

    rename.delete();
    assert_eq!(rename.draft(), "caé");
    assert_eq!(rename.cursor_char_index(), 3);

    rename.move_home();
    assert_eq!(rename.cursor_char_index(), 0);
    rename.insert_text("☕ ");
    assert_eq!(rename.draft(), "☕ caé");

    rename.move_end();
    assert_eq!(rename.cursor_char_index(), 5);
    assert_eq!(rename.split_at_cursor(), ("☕ caé", ""));
}

#[test]
fn inline_rename_commits_blank_names_as_clear_and_sanitizes_pasted_newlines() {
    let session_id = SessionId::new(7);
    let mut rename = InlineSessionRename::new(session_id, "Original");

    rename.backspace();
    assert_eq!(rename.draft(), "");
    assert_eq!(
        rename.commit(),
        InlineRenameOutcome::Commit(session_id, String::new())
    );
    rename.select_all();
    assert!(!rename.is_all_selected());

    rename.insert_text("   \t  ");
    assert_eq!(
        rename.commit(),
        InlineRenameOutcome::Commit(session_id, String::new())
    );

    rename.select_all();
    rename.insert_text("Line One\r\nLine Two\t");
    assert_eq!(rename.draft(), "Line One Line Two ");
    assert_eq!(
        rename.commit(),
        InlineRenameOutcome::Commit(session_id, "Line One Line Two".into())
    );
}

#[test]
fn inline_rename_enforces_max_title_length_on_both_sides_of_boundary() {
    let session_id = SessionId::new(5);
    let exact = "a".repeat(MAX_SESSION_TITLE_CHARS);
    let mut rename = InlineSessionRename::new(session_id, &exact);
    assert_eq!(rename.draft().chars().count(), MAX_SESSION_TITLE_CHARS);

    rename.move_end();
    rename.insert_text("z");
    assert_eq!(rename.draft().chars().count(), MAX_SESSION_TITLE_CHARS);
    assert_eq!(rename.draft(), exact);

    let over_limit = "b".repeat(MAX_SESSION_TITLE_CHARS + 1);
    let clamped = InlineSessionRename::new(session_id, &over_limit);
    assert_eq!(clamped.draft().chars().count(), MAX_SESSION_TITLE_CHARS);
}

#[test]
fn inline_rename_handles_key_events_including_tab_option_chars_and_ctrl_shortcuts() {
    let session_id = SessionId::new(9);
    let mut rename = InlineSessionRename::new(session_id, "old");

    assert_eq!(
        rename.handle_key("tab", Some("\t"), false, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(rename.draft(), "old");
    assert!(rename.is_all_selected());

    assert_eq!(
        rename.handle_key("escape", None, false, false),
        InlineRenameOutcome::Cancel
    );

    assert_eq!(
        rename.handle_key("n", Some("n"), false, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(
        rename.handle_key("space", Some(" "), false, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(
        rename.handle_key("-", Some("—"), false, true),
        InlineRenameOutcome::Continue
    );
    assert_eq!(rename.draft(), "n —");

    assert_eq!(
        rename.handle_key("a", None, true, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(rename.cursor_char_index(), 0);
    assert_eq!(
        rename.handle_key("e", None, true, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(rename.cursor_char_index(), 3);
    assert_eq!(
        rename.handle_key("u", None, true, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(rename.draft(), "");

    assert_eq!(
        rename.handle_key("a", Some("api"), false, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(
        rename.handle_key("enter", None, false, false),
        InlineRenameOutcome::Commit(session_id, "api".into())
    );
}

#[test]
fn inline_sidebar_rename_supports_folder_and_session_targets_with_distinct_char_limits() {
    let mut folder_rename = InlineSidebarRename::for_folder("folder-1", "New Folder");
    assert_eq!(
        folder_rename.target(),
        &SidebarRenameTarget::Folder("folder-1".into())
    );
    assert!(folder_rename.is_all_selected());
    assert_eq!(folder_rename.draft(), "New Folder");

    assert_eq!(
        folder_rename.handle_key("a", Some("Agents"), false, false),
        InlineSidebarRenameOutcome::Continue
    );
    assert_eq!(
        folder_rename.handle_key("enter", None, false, false),
        InlineSidebarRenameOutcome::Commit(
            SidebarRenameTarget::Folder("folder-1".into()),
            "Agents".into()
        )
    );

    let over_folder_limit = "f".repeat(MAX_FOLDER_NAME_CHARS + 8);
    let clamped_folder = InlineSidebarRename::for_folder("folder-2", &over_folder_limit);
    assert_eq!(
        clamped_folder.draft().chars().count(),
        MAX_FOLDER_NAME_CHARS
    );

    let mut blank_folder = InlineSidebarRename::for_folder("folder-3", "   ");
    assert_eq!(blank_folder.commit(), InlineSidebarRenameOutcome::Cancel);
    assert_eq!(
        blank_folder.handle_key("escape", None, false, false),
        InlineSidebarRenameOutcome::Cancel
    );

    let session_id = SessionId::new(11);
    let mut session_rename = InlineSidebarRename::for_session(session_id, "shell");
    assert_eq!(
        session_rename.target(),
        &SidebarRenameTarget::Session(session_id)
    );
    assert_eq!(
        session_rename.handle_key("enter", None, false, false),
        InlineSidebarRenameOutcome::Commit(
            SidebarRenameTarget::Session(session_id),
            "shell".into()
        )
    );
}
