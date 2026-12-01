use code_buddy_core::SessionId;

/// Maximum character count accepted for a manually entered Session title so Sidebar rows stay bounded.
pub const MAX_SESSION_TITLE_CHARS: usize = 128;

/// Outcome produced by handling a key event or commit request on an active `InlineSessionRename`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineRenameOutcome {
    /// Stay in inline edit mode after updating the draft or cursor.
    Continue,
    /// Commit the trimmed non-empty title for the target Session and exit edit mode.
    Commit(SessionId, String),
    /// Cancel editing without modifying the Session's existing title.
    Cancel,
}

/// Pure-Rust inline text editor state for manually renaming a Sidebar Session row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSessionRename {
    /// Target Session whose title will be updated when the rename commits.
    session_id: SessionId,
    /// Current sanitized single-line draft text being edited by the user.
    draft: String,
    /// Zero-based Unicode scalar insertion cursor offset within `draft`.
    cursor_char_index: usize,
    /// Whether the entire draft is highlighted so the next typed character or backspace replaces it.
    select_all: bool,
}

impl InlineSessionRename {
    /// Starts an inline rename session pre-populated with `initial_title`, initially selected when non-empty.
    pub fn new(session_id: SessionId, initial_title: &str) -> Self {
        let sanitized = sanitize_single_line(initial_title, MAX_SESSION_TITLE_CHARS);
        let cursor_char_index = sanitized.chars().count();
        let select_all = !sanitized.is_empty();
        Self {
            session_id,
            draft: sanitized,
            cursor_char_index,
            select_all,
        }
    }

    /// Returns the identifier of the Session currently being renamed.
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Returns the current unvalidated draft title string.
    pub fn draft(&self) -> &str {
        &self.draft
    }

    /// Returns the zero-based Unicode scalar cursor position inside `draft`.
    pub const fn cursor_char_index(&self) -> usize {
        self.cursor_char_index
    }

    /// Returns `true` when the entire draft is currently highlighted for replacement.
    pub const fn is_all_selected(&self) -> bool {
        self.select_all
    }

    /// Highlights the entire draft (`Cmd+A`) when non-empty, keeping the caret visible on empty drafts.
    pub fn select_all(&mut self) {
        self.select_all = !self.draft.is_empty();
        self.cursor_char_index = self.draft.chars().count();
    }

    /// Splits `draft` into `(before_cursor, after_cursor)` on a valid UTF-8 character boundary.
    pub fn split_at_cursor(&self) -> (&str, &str) {
        let byte_index = char_index_to_byte_index(&self.draft, self.cursor_char_index);
        self.draft.split_at(byte_index)
    }

    /// Inserts single-line sanitized text at the cursor, replacing the draft first if `select_all` is active.
    pub fn insert_text(&mut self, raw: &str) {
        let base_char_count = if self.select_all {
            0
        } else {
            self.draft.chars().count()
        };
        if base_char_count >= MAX_SESSION_TITLE_CHARS {
            return;
        }
        let remaining_budget = MAX_SESSION_TITLE_CHARS - base_char_count;
        let clean = sanitize_single_line(raw, remaining_budget);
        if clean.is_empty() {
            return;
        }
        if self.select_all {
            self.clear_draft();
        }
        let byte_index = char_index_to_byte_index(&self.draft, self.cursor_char_index);
        self.draft.insert_str(byte_index, &clean);
        self.cursor_char_index += clean.chars().count();
    }

    /// Deletes the entire draft when selected, or removes the Unicode scalar immediately before the cursor.
    pub fn backspace(&mut self) {
        if self.select_all {
            self.clear_draft();
            return;
        }
        if self.cursor_char_index == 0 {
            return;
        }
        let prev_char = self.cursor_char_index - 1;
        let start_byte = char_index_to_byte_index(&self.draft, prev_char);
        let end_byte = char_index_to_byte_index(&self.draft, self.cursor_char_index);
        self.draft.replace_range(start_byte..end_byte, "");
        self.cursor_char_index = prev_char;
    }

    /// Deletes the entire draft when selected, or removes the Unicode scalar immediately after the cursor.
    pub fn delete(&mut self) {
        if self.select_all {
            self.clear_draft();
            return;
        }
        let char_count = self.draft.chars().count();
        if self.cursor_char_index >= char_count {
            return;
        }
        let start_byte = char_index_to_byte_index(&self.draft, self.cursor_char_index);
        let end_byte = char_index_to_byte_index(&self.draft, self.cursor_char_index + 1);
        self.draft.replace_range(start_byte..end_byte, "");
    }

    /// Moves the cursor one character left, or collapses an active selection to the start of the draft.
    pub fn move_left(&mut self) {
        if self.select_all {
            self.select_all = false;
            self.cursor_char_index = 0;
            return;
        }
        if self.cursor_char_index > 0 {
            self.cursor_char_index -= 1;
        }
    }

    /// Moves the cursor one character right, or collapses an active selection to the end of the draft.
    pub fn move_right(&mut self) {
        let char_count = self.draft.chars().count();
        if self.select_all {
            self.select_all = false;
            self.cursor_char_index = char_count;
            return;
        }
        if self.cursor_char_index < char_count {
            self.cursor_char_index += 1;
        }
    }

    /// Moves the cursor to the beginning of the draft and clears selection.
    pub fn move_home(&mut self) {
        self.select_all = false;
        self.cursor_char_index = 0;
    }

    /// Moves the cursor to the end of the draft and clears selection.
    pub fn move_end(&mut self) {
        self.select_all = false;
        self.cursor_char_index = self.draft.chars().count();
    }

    /// Finalizes editing: returns `Commit` for non-blank trimmed titles, or `Cancel` for blank drafts.
    pub fn commit(&self) -> InlineRenameOutcome {
        let trimmed = self.draft.trim();
        if trimmed.is_empty() {
            InlineRenameOutcome::Cancel
        } else {
            InlineRenameOutcome::Commit(self.session_id, trimmed.to_string())
        }
    }

    /// Processes a single non-platform key event cleanly without allowing any keystroke to escape to a PTY.
    pub fn handle_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        control: bool,
        alt: bool,
    ) -> InlineRenameOutcome {
        if control {
            match key {
                "a" => self.move_home(),
                "e" => self.move_end(),
                "u" => self.clear_draft(),
                _ => {}
            }
            return InlineRenameOutcome::Continue;
        }

        if alt {
            if let Some(text) = key_char {
                self.insert_text(text);
            }
            return InlineRenameOutcome::Continue;
        }

        match key {
            "enter" => self.commit(),
            "escape" => InlineRenameOutcome::Cancel,
            "tab" => InlineRenameOutcome::Continue,
            "backspace" => {
                self.backspace();
                InlineRenameOutcome::Continue
            }
            "delete" => {
                self.delete();
                InlineRenameOutcome::Continue
            }
            "left" => {
                self.move_left();
                InlineRenameOutcome::Continue
            }
            "right" => {
                self.move_right();
                InlineRenameOutcome::Continue
            }
            "home" => {
                self.move_home();
                InlineRenameOutcome::Continue
            }
            "end" => {
                self.move_end();
                InlineRenameOutcome::Continue
            }
            "space" => {
                self.insert_text(" ");
                InlineRenameOutcome::Continue
            }
            _ => {
                if let Some(text) = key_char {
                    self.insert_text(text);
                }
                InlineRenameOutcome::Continue
            }
        }
    }

    /// Clears the draft buffer, resets the cursor to index 0, and clears any full-selection flag.
    fn clear_draft(&mut self) {
        self.draft.clear();
        self.cursor_char_index = 0;
        self.select_all = false;
    }
}

/// Converts a zero-based Unicode scalar index into its UTF-8 byte offset within `text` (clamping to `text.len()`).
fn char_index_to_byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte_idx, _)| byte_idx)
}

/// Normalizes pasted or typed title text to a single line (mapping `\r\n`/`\n`/`\t` to spaces, stripping other controls) capped at `max_chars`.
fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut output = String::new();
    let mut count = 0usize;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if count >= max_chars {
            break;
        }
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                output.push(' ');
                count += 1;
            }
            '\n' | '\t' => {
                output.push(' ');
                count += 1;
            }
            c if c.is_control() => {}
            c => {
                output.push(c);
                count += 1;
            }
        }
    }
    output
}
