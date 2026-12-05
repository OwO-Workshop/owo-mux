use owo_mux_core::SessionId;

pub use owo_mux_core::{MAX_FOLDER_NAME_CHARS, MAX_SESSION_TITLE_CHARS};

/// Entity being renamed inline in the Left Sessions Sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarRenameTarget {
    /// Renaming a Session row title.
    Session(SessionId),
    /// Renaming a Sidebar Session folder header name.
    Folder(String),
}

/// Outcome produced by handling a key event or commit request on an active `InlineSidebarRename`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSidebarRenameOutcome {
    /// Stay in inline edit mode after updating the draft or cursor.
    Continue,
    /// Commit the trimmed name (blank only for a Session, meaning "clear the user-chosen name") and exit edit mode.
    Commit(SidebarRenameTarget, String),
    /// Cancel editing without modifying the target entity's existing name.
    Cancel,
}

/// Pure-Rust inline text editor state shared by both Sidebar Session rows and Folder headers (`RULE-027`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSidebarRename {
    /// Target Session or Folder whose title/name will be updated on commit.
    target: SidebarRenameTarget,
    /// Current sanitized single-line draft text being edited by the user.
    draft: String,
    /// Zero-based Unicode scalar insertion cursor offset within `draft`.
    cursor_char_index: usize,
    /// Whether the entire draft is highlighted so the next typed character or backspace replaces it.
    select_all: bool,
    /// Maximum Unicode scalar count permitted for this rename target.
    max_chars: usize,
}

impl InlineSidebarRename {
    /// Starts an inline rename session for a Session row capped at `MAX_SESSION_TITLE_CHARS`.
    pub fn for_session(session_id: SessionId, initial_title: &str) -> Self {
        Self::new_with_limit(
            SidebarRenameTarget::Session(session_id),
            initial_title,
            MAX_SESSION_TITLE_CHARS,
        )
    }

    /// Starts an inline rename session for a Sidebar folder header capped at `MAX_FOLDER_NAME_CHARS`.
    pub fn for_folder(folder_id: impl Into<String>, initial_name: &str) -> Self {
        Self::new_with_limit(
            SidebarRenameTarget::Folder(folder_id.into()),
            initial_name,
            MAX_FOLDER_NAME_CHARS,
        )
    }

    /// Initializes a single-line inline rename state for `target` bounded to `max_chars`.
    fn new_with_limit(target: SidebarRenameTarget, initial_text: &str, max_chars: usize) -> Self {
        let sanitized = sanitize_single_line(initial_text, max_chars);
        let cursor_char_index = sanitized.chars().count();
        let select_all = !sanitized.is_empty();
        Self {
            target,
            draft: sanitized,
            cursor_char_index,
            select_all,
            max_chars,
        }
    }

    /// Returns the target Session or Folder currently being renamed.
    pub fn target(&self) -> &SidebarRenameTarget {
        &self.target
    }

    /// Returns the Session identifier if this rename targets a Session row.
    pub const fn session_id(&self) -> Option<SessionId> {
        match self.target {
            SidebarRenameTarget::Session(session_id) => Some(session_id),
            SidebarRenameTarget::Folder(_) => None,
        }
    }

    /// Returns the folder identifier if this rename targets a Sidebar folder header.
    pub fn folder_id(&self) -> Option<&str> {
        match &self.target {
            SidebarRenameTarget::Session(_) => None,
            SidebarRenameTarget::Folder(folder_id) => Some(folder_id.as_str()),
        }
    }

    /// Returns the current unvalidated draft string.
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
        if base_char_count >= self.max_chars {
            return;
        }
        let remaining_budget = self.max_chars - base_char_count;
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

    /// Finalizes editing: returns `Commit` with the trimmed text, except a blank Folder draft which returns `Cancel`.
    ///
    /// A blank Session draft commits `""`, which clears the user-chosen name and returns the Session to auto-naming.
    pub fn commit(&self) -> InlineSidebarRenameOutcome {
        let trimmed = self.draft.trim();
        if trimmed.is_empty() && matches!(self.target, SidebarRenameTarget::Folder(_)) {
            InlineSidebarRenameOutcome::Cancel
        } else {
            InlineSidebarRenameOutcome::Commit(self.target.clone(), trimmed.to_string())
        }
    }

    /// Processes a single non-platform key event cleanly without allowing any keystroke to escape to a PTY.
    pub fn handle_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        control: bool,
        alt: bool,
    ) -> InlineSidebarRenameOutcome {
        if control {
            match key {
                "a" => self.move_home(),
                "e" => self.move_end(),
                "u" => self.clear_draft(),
                _ => {}
            }
            return InlineSidebarRenameOutcome::Continue;
        }

        if alt {
            if let Some(text) = key_char {
                self.insert_text(text);
            }
            return InlineSidebarRenameOutcome::Continue;
        }

        match key {
            "enter" => self.commit(),
            "escape" => InlineSidebarRenameOutcome::Cancel,
            "tab" => InlineSidebarRenameOutcome::Continue,
            "backspace" => {
                self.backspace();
                InlineSidebarRenameOutcome::Continue
            }
            "delete" => {
                self.delete();
                InlineSidebarRenameOutcome::Continue
            }
            "left" => {
                self.move_left();
                InlineSidebarRenameOutcome::Continue
            }
            "right" => {
                self.move_right();
                InlineSidebarRenameOutcome::Continue
            }
            "home" => {
                self.move_home();
                InlineSidebarRenameOutcome::Continue
            }
            "end" => {
                self.move_end();
                InlineSidebarRenameOutcome::Continue
            }
            "space" => {
                self.insert_text(" ");
                InlineSidebarRenameOutcome::Continue
            }
            _ => {
                if let Some(text) = key_char {
                    self.insert_text(text);
                }
                InlineSidebarRenameOutcome::Continue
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

/// Outcome produced by handling a key event or commit request on an active `InlineSessionRename`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineRenameOutcome {
    /// Stay in inline edit mode after updating the draft or cursor.
    Continue,
    /// Commit the trimmed title (blank clears the user-chosen name) for the target Session and exit edit mode.
    Commit(SessionId, String),
    /// Cancel editing without modifying the Session's existing title.
    Cancel,
}

/// Pure-Rust inline text editor state for manually renaming a Sidebar Session row, delegating to `InlineSidebarRename` (`RULE-027`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSessionRename {
    /// Target Session whose title will be updated when the rename commits.
    session_id: SessionId,
    /// Shared single-line inline rename buffer.
    inner: InlineSidebarRename,
}

impl InlineSessionRename {
    /// Starts an inline rename session pre-populated with `initial_title`, initially selected when non-empty.
    pub fn new(session_id: SessionId, initial_title: &str) -> Self {
        Self {
            session_id,
            inner: InlineSidebarRename::for_session(session_id, initial_title),
        }
    }

    /// Returns the identifier of the Session currently being renamed.
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Returns the current unvalidated draft title string.
    pub fn draft(&self) -> &str {
        self.inner.draft()
    }

    /// Returns the zero-based Unicode scalar cursor position inside `draft`.
    pub const fn cursor_char_index(&self) -> usize {
        self.inner.cursor_char_index()
    }

    /// Returns `true` when the entire draft is currently highlighted for replacement.
    pub const fn is_all_selected(&self) -> bool {
        self.inner.is_all_selected()
    }

    /// Highlights the entire draft (`Cmd+A`) when non-empty, keeping the caret visible on empty drafts.
    pub fn select_all(&mut self) {
        self.inner.select_all();
    }

    /// Splits `draft` into `(before_cursor, after_cursor)` on a valid UTF-8 character boundary.
    pub fn split_at_cursor(&self) -> (&str, &str) {
        self.inner.split_at_cursor()
    }

    /// Inserts single-line sanitized text at the cursor, replacing the draft first if `select_all` is active.
    pub fn insert_text(&mut self, raw: &str) {
        self.inner.insert_text(raw);
    }

    /// Deletes the entire draft when selected, or removes the Unicode scalar immediately before the cursor.
    pub fn backspace(&mut self) {
        self.inner.backspace();
    }

    /// Deletes the entire draft when selected, or removes the Unicode scalar immediately after the cursor.
    pub fn delete(&mut self) {
        self.inner.delete();
    }

    /// Moves the cursor one character left, or collapses an active selection to the start of the draft.
    pub fn move_left(&mut self) {
        self.inner.move_left();
    }

    /// Moves the cursor one character right, or collapses an active selection to the end of the draft.
    pub fn move_right(&mut self) {
        self.inner.move_right();
    }

    /// Moves the cursor to the beginning of the draft and clears selection.
    pub fn move_home(&mut self) {
        self.inner.move_home();
    }

    /// Moves the cursor to the end of the draft and clears selection.
    pub fn move_end(&mut self) {
        self.inner.move_end();
    }

    /// Finalizes editing: returns `Commit` with the trimmed title; a blank title clears the user-chosen name.
    pub fn commit(&self) -> InlineRenameOutcome {
        self.map_outcome(self.inner.commit())
    }

    /// Processes a single non-platform key event cleanly without allowing any keystroke to escape to a PTY.
    pub fn handle_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        control: bool,
        alt: bool,
    ) -> InlineRenameOutcome {
        let outcome = self.inner.handle_key(key, key_char, control, alt);
        self.map_outcome(outcome)
    }

    /// Projects a generic `InlineSidebarRenameOutcome` back onto the Session-specific `InlineRenameOutcome`.
    fn map_outcome(&self, outcome: InlineSidebarRenameOutcome) -> InlineRenameOutcome {
        match outcome {
            InlineSidebarRenameOutcome::Continue => InlineRenameOutcome::Continue,
            InlineSidebarRenameOutcome::Commit(_, title) => {
                InlineRenameOutcome::Commit(self.session_id, title)
            }
            InlineSidebarRenameOutcome::Cancel => InlineRenameOutcome::Cancel,
        }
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
