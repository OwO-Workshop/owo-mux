use code_buddy_app::{InlineRenameOutcome, InlineSessionRename};
use code_buddy_core::SessionId;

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
fn inline_rename_ignores_blank_or_whitespace_names_on_commit_and_sanitizes_pasted_newlines() {
    let session_id = SessionId::new(7);
    let mut rename = InlineSessionRename::new(session_id, "Original");

    rename.backspace();
    assert_eq!(rename.draft(), "");
    assert_eq!(rename.commit(), InlineRenameOutcome::Cancel);

    rename.insert_text("   \t  ");
    assert_eq!(rename.commit(), InlineRenameOutcome::Cancel);

    rename.select_all();
    rename.insert_text("Line One\r\nLine Two\t");
    assert_eq!(rename.draft(), "Line One Line Two ");
    assert_eq!(
        rename.commit(),
        InlineRenameOutcome::Commit(session_id, "Line One Line Two".into())
    );
}

#[test]
fn inline_rename_handles_key_events_for_enter_escape_navigation_and_editing() {
    let session_id = SessionId::new(9);
    let mut rename = InlineSessionRename::new(session_id, "old");

    assert_eq!(
        rename.handle_key("escape", None, false, false, false),
        InlineRenameOutcome::Cancel
    );

    assert_eq!(
        rename.handle_key("a", Some("n"), false, false, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(
        rename.handle_key("e", Some("e"), false, false, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(
        rename.handle_key("w", Some("w"), false, false, false),
        InlineRenameOutcome::Continue
    );
    assert_eq!(
        rename.handle_key("enter", None, false, false, false),
        InlineRenameOutcome::Commit(session_id, "new".into())
    );
}
