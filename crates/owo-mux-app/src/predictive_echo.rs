//! Opt-in predictive local echo for high-latency remote panes (`#410`).
//!
//! Typed printable characters are drawn dimmed at the cursor before the remote echo arrives. Each
//! prediction is pinned to an absolute scrollback row, so scrolling output does not move it. Once
//! the real cursor passes a predicted cell, the cell confirms it (the real glyph takes over) or
//! rolls back every prediction. As in mosh, a fresh epoch (after any key that is not predicted, or
//! a rollback) keeps its predictions hidden until one is confirmed, so a password typed after
//! Enter is never drawn.

use std::sync::Arc;
use std::time::Duration;

use owo_mux_core::{
    ABSENT_ROW_ID, CellGlyph, CellSemanticContent, ECHO_LATENCY_MAX_SAMPLE, EchoLatencySummary,
    SessionId, TerminalCell, TerminalCellStyle, TerminalKeyInput, TerminalSnapshot,
};

/// Median echo latency above which a pane gets predictions (WezTerm `local_echo_threshold_ms`).
pub const PREDICTIVE_ECHO_THRESHOLD: Duration = Duration::from_millis(30);

/// Age past which an unconfirmed prediction is rolled back, matching the echo estimator's window.
const PREDICTION_EXPIRY_MS: u64 = ECHO_LATENCY_MAX_SAMPLE.as_millis() as u64;

/// Pane state sampled when a key is sent, deciding whether that key may be predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PredictionGate {
    /// Rolling echo latency of the pane (`None` for local panes or before the first sample).
    pub echo_latency: Option<EchoLatencySummary>,
    /// Alternate screen active: full-screen apps draw their own input.
    pub alternate_screen: bool,
    /// Any DECSET mouse tracking active.
    pub mouse_tracking: bool,
    /// Viewport pinned to the live area (not scrolled into history).
    pub viewport_live: bool,
}

impl PredictionGate {
    /// Returns `true` when the pane is slow enough and in a mode where typed text echoes in place.
    fn allows(self) -> bool {
        !self.alternate_screen
            && !self.mouse_tracking
            && self.viewport_live
            && self
                .echo_latency
                .is_some_and(|latency| latency.p50 > PREDICTIVE_ECHO_THRESHOLD)
    }
}

/// One typed character expected at absolute scrollback `row` and `col`, sent at `sent_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Prediction {
    row: u64,
    col: u16,
    ch: char,
    sent_ms: u64,
}

/// Predictions for the one Session that receives keystrokes.
#[derive(Debug, Default)]
pub struct PredictiveEcho {
    session_id: Option<SessionId>,
    pending: Vec<Prediction>,
    /// A prediction in this epoch was confirmed, so pending ones are drawn.
    trusted: bool,
}

impl PredictiveEcho {
    /// Returns `true` when `on_key` would read the cursor, so the caller needs a fresh pre-key snapshot.
    pub fn needs_fresh_snapshot(&self, input: &TerminalKeyInput, gate: PredictionGate) -> bool {
        self.pending.is_empty() && gate.allows() && predictable_char(input).is_some()
    }

    /// Notes a key just written to `session_id`; predicts it when allowed, otherwise rolls back.
    ///
    /// `snapshot` is the pane before the key's echo. Returns `true` when the drawn overlay changed.
    pub fn on_key(
        &mut self,
        session_id: SessionId,
        input: &TerminalKeyInput,
        gate: PredictionGate,
        snapshot: &TerminalSnapshot,
        now_ms: u64,
    ) -> bool {
        let was_drawn = self.is_drawn();
        if self.session_id != Some(session_id) {
            self.reset();
            self.session_id = Some(session_id);
        }
        let next_cell = match self.pending.last() {
            Some(last) => Some((last.row, last.col.saturating_add(1))),
            None => cursor_cell(snapshot),
        };
        match (predictable_char(input).filter(|_| gate.allows()), next_cell) {
            (Some(ch), Some((row, col))) if fits_one_cell(snapshot, row, col) => {
                self.pending.push(Prediction {
                    row,
                    col,
                    ch,
                    sent_ms: now_ms,
                });
                self.trusted
            }
            _ => {
                self.reset();
                was_drawn
            }
        }
    }

    /// Drops every prediction and starts a hidden epoch (paste, resize, setting off); returns `true` when the overlay changed.
    pub fn rollback(&mut self) -> bool {
        let was_drawn = self.is_drawn();
        self.reset();
        was_drawn
    }

    /// Confirms or rolls back predictions against the real `snapshot` of `active` at `now_ms`.
    pub fn reconcile(
        &mut self,
        active: Option<SessionId>,
        snapshot: &TerminalSnapshot,
        now_ms: u64,
    ) {
        if self.session_id != active || self.expire(now_ms) {
            self.reset();
            return;
        }
        let Some(cursor) = cursor_cell(snapshot) else {
            return;
        };
        while let Some(&first) = self.pending.first() {
            if cursor <= (first.row, first.col) {
                return;
            }
            let echoed = viewport_row(snapshot, first.row)
                .and_then(|row| snapshot.cell(usize::from(row), usize::from(first.col)))
                .is_some_and(|cell| cell.glyph == CellGlyph::from_char(first.ch));
            if !echoed {
                self.reset();
                return;
            }
            self.pending.remove(0);
            self.trusted = true;
        }
    }

    /// Returns `snapshot` with drawn predictions as faint cells and the cursor after them.
    ///
    /// Hands back the same `Arc` when nothing is drawn. Touched rows lose their row id so the
    /// painter's shaped-row cache neither serves the real row nor keeps the predicted one.
    pub fn overlay(
        &self,
        active: Option<SessionId>,
        snapshot: Arc<TerminalSnapshot>,
    ) -> Arc<TerminalSnapshot> {
        if !self.is_drawn() || self.session_id != active {
            return snapshot;
        }
        // shortcut: clones the grid every frame while predictions show; cache the overlay if typing profiles show it.
        let mut predicted = Arc::unwrap_or_clone(snapshot);
        for prediction in &self.pending {
            let Some(row) = viewport_row(&predicted, prediction.row).map(usize::from) else {
                continue;
            };
            if let Some(cell) = predicted
                .row_cells_mut(row)
                .and_then(|cells| cells.get_mut(usize::from(prediction.col)))
            {
                *cell = TerminalCell {
                    glyph: CellGlyph::from_char(prediction.ch),
                    style: TerminalCellStyle {
                        faint: true,
                        ..TerminalCellStyle::default()
                    },
                    display_width: 1,
                    semantic_content: CellSemanticContent::Input,
                };
            }
            if let Some(meta) = predicted.row_meta.get_mut(row) {
                meta.row_id = ABSENT_ROW_ID;
            }
        }
        if let Some(last) = self.pending.last()
            && predicted.cursor.visible
            && let Some(row) = viewport_row(&predicted, last.row)
        {
            predicted.cursor.row = row;
            predicted.cursor.col = last
                .col
                .saturating_add(1)
                .min(predicted.cols.saturating_sub(1));
            predicted.cursor.at_wide_tail = false;
        }
        Arc::new(predicted)
    }

    /// Returns when the oldest pending prediction expires, if any.
    pub fn deadline_ms(&self) -> Option<u64> {
        self.pending
            .first()
            .map(|first| first.sent_ms.saturating_add(PREDICTION_EXPIRY_MS))
    }

    /// Rolls back once the oldest prediction has waited past its expiry; returns `true` when the overlay changed.
    pub fn expire_due(&mut self, now_ms: u64) -> bool {
        if !self.expire(now_ms) {
            return false;
        }
        let was_drawn = self.is_drawn();
        self.reset();
        was_drawn
    }

    /// Returns `true` once the oldest prediction is past its expiry.
    fn expire(&self, now_ms: u64) -> bool {
        self.deadline_ms()
            .is_some_and(|deadline| now_ms >= deadline)
    }

    /// Returns `true` when predictions are pending in a trusted epoch.
    fn is_drawn(&self) -> bool {
        self.trusted && !self.pending.is_empty()
    }

    /// Clears pending predictions and distrusts the epoch.
    fn reset(&mut self) {
        self.pending.clear();
        self.trusted = false;
    }
}

/// Returns the character a key types when it is one printable ASCII char with no Ctrl/Alt/Cmd.
///
/// shortcut: ASCII only, so every prediction is one cell wide; add width-aware Unicode if non-ASCII typing over SSH matters.
fn predictable_char(input: &TerminalKeyInput) -> Option<char> {
    let modifiers = input.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform {
        return None;
    }
    let mut chars = input.key_char.as_deref()?.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && (ch.is_ascii_graphic() || ch == ' ')).then_some(ch)
}

/// Absolute `(row, col)` of the visible cursor, or `None` when it is hidden, off-screen or on a wide tail.
fn cursor_cell(snapshot: &TerminalSnapshot) -> Option<(u64, u16)> {
    (snapshot.cursor.visible && !snapshot.cursor.at_wide_tail).then(|| {
        (
            snapshot.scrollback.viewport_top + u64::from(snapshot.cursor.row),
            snapshot.cursor.col,
        )
    })
}

/// Converts an absolute scrollback row to a viewport row, or `None` when it is out of view.
fn viewport_row(snapshot: &TerminalSnapshot, row: u64) -> Option<u16> {
    let offset = row.checked_sub(snapshot.scrollback.viewport_top)?;
    u16::try_from(offset)
        .ok()
        .filter(|offset| *offset < snapshot.rows)
}

/// Returns `true` when `(row, col)` is a narrow in-view cell left of the last column.
///
/// The last column is refused: the cursor parks on it with a pending wrap, so its echo never passes the cursor.
fn fits_one_cell(snapshot: &TerminalSnapshot, row: u64, col: u16) -> bool {
    col.saturating_add(1) < snapshot.cols
        && viewport_row(snapshot, row)
            .and_then(|row| snapshot.cell(usize::from(row), usize::from(col)))
            .is_some_and(|cell| cell.display_width == 1)
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{CoreError, KeyModifiers, TerminalBackend, TerminalSize};

    use super::*;
    use crate::ghostty_backend::GhosttyTerminalBackend;

    const PANE: SessionId = SessionId::new(7);
    const SIMULATED_LATENCY: Duration = Duration::from_millis(100);

    fn remote_gate(latency: Duration) -> PredictionGate {
        PredictionGate {
            echo_latency: Some(EchoLatencySummary {
                sample_count: 8,
                p50: latency,
                p90: latency,
            }),
            alternate_screen: false,
            mouse_tracking: false,
            viewport_live: true,
        }
    }

    fn typed(text: &str) -> TerminalKeyInput {
        TerminalKeyInput {
            key: text.to_lowercase(),
            key_char: Some(text.to_string()),
            modifiers: KeyModifiers::default(),
        }
    }

    fn named(key: &str) -> TerminalKeyInput {
        TerminalKeyInput {
            key: key.to_string(),
            key_char: None,
            modifiers: KeyModifiers::default(),
        }
    }

    /// Ghostty-backed pane whose remote echoes each key `SIMULATED_LATENCY` after it is sent.
    struct LaggyPane {
        terminal: GhosttyTerminalBackend,
        echo: PredictiveEcho,
        now_ms: u64,
        gate: PredictionGate,
    }

    impl LaggyPane {
        fn new(prompt: &[u8]) -> Result<Self, CoreError> {
            let mut terminal = GhosttyTerminalBackend::new(TerminalSize::new(20, 4, 8, 16)?)?;
            terminal.feed_bytes(prompt)?;
            Ok(Self {
                terminal,
                echo: PredictiveEcho::default(),
                now_ms: 0,
                gate: remote_gate(SIMULATED_LATENCY),
            })
        }

        fn key(&mut self, input: &TerminalKeyInput) -> Result<bool, CoreError> {
            let snapshot = self.terminal.snapshot()?;
            Ok(self
                .echo
                .on_key(PANE, input, self.gate, &snapshot, self.now_ms))
        }

        /// Lets the simulated latency pass, then the remote writes `output`.
        fn remote_echo(&mut self, output: &[u8]) -> Result<(), CoreError> {
            self.now_ms += u64::try_from(SIMULATED_LATENCY.as_millis()).unwrap_or(u64::MAX);
            self.terminal.feed_bytes(output)
        }

        /// Paints one frame: reconcile against the real grid, then overlay.
        fn frame(&mut self) -> Result<Arc<TerminalSnapshot>, CoreError> {
            let real = self.terminal.snapshot_shared()?;
            self.echo.reconcile(Some(PANE), &real, self.now_ms);
            Ok(self.echo.overlay(Some(PANE), real))
        }
    }

    fn cell(snapshot: &TerminalSnapshot, col: u16) -> Result<TerminalCell, CoreError> {
        snapshot
            .cell(0, usize::from(col))
            .copied()
            .ok_or_else(|| CoreError::backend("test", format!("no cell at column {col}")))
    }

    fn row_text(snapshot: &TerminalSnapshot) -> Result<String, CoreError> {
        let cells = snapshot
            .row_cells(0)
            .ok_or_else(|| CoreError::backend("test", "no row 0"))?;
        Ok(cells
            .iter()
            .map(|cell| cell.glyph.inline_char().unwrap_or(' '))
            .collect::<String>()
            .trim_end()
            .to_string())
    }

    /// Types `l` and lets it echo, so the epoch is trusted.
    fn trusted_pane() -> Result<LaggyPane, CoreError> {
        let mut pane = LaggyPane::new(b"$ ")?;
        pane.key(&typed("l"))?;
        pane.remote_echo(b"l")?;
        pane.frame()?;
        Ok(pane)
    }

    #[test]
    fn simulated_100ms_latency_draws_keys_dimmed_on_the_next_frame_then_real_output_replaces_them()
    -> Result<(), CoreError> {
        let mut pane = trusted_pane()?;

        assert!(pane.key(&typed("s"))?, "a trusted prediction repaints");
        assert!(pane.key(&typed(" "))?);
        assert!(pane.key(&typed("-"))?);
        let predicted = pane.frame()?;
        assert_eq!(row_text(&predicted)?, "$ ls -");
        for col in 3..=5 {
            assert!(cell(&predicted, col)?.style.faint, "column {col} is dimmed");
        }
        assert!(!cell(&predicted, 2)?.style.faint, "the echoed `l` is real");
        assert_eq!((predicted.cursor.row, predicted.cursor.col), (0, 6));
        assert_eq!(
            predicted.row_meta.first().map(|meta| meta.row_id),
            Some(ABSENT_ROW_ID),
            "an overlaid row bypasses the shaped-row cache"
        );
        assert_ne!(
            pane.terminal
                .snapshot()?
                .row_meta
                .first()
                .map(|meta| meta.row_id),
            Some(ABSENT_ROW_ID),
            "the real row keeps its cache identity"
        );

        pane.remote_echo(b"s -")?;
        let real = pane.frame()?;
        assert_eq!(row_text(&real)?, "$ ls -");
        assert!((2..=5).all(|col| cell(&real, col).is_ok_and(|cell| !cell.style.faint)));
        assert_eq!(pane.echo.deadline_ms(), None, "every prediction confirmed");
        Ok(())
    }

    #[test]
    fn a_new_epoch_tracks_predictions_without_drawing_them_until_one_echoes()
    -> Result<(), CoreError> {
        let mut pane = LaggyPane::new(b"Password: ")?;
        assert!(!pane.key(&typed("h"))?);
        assert!(!pane.key(&typed("i"))?);
        let frame = pane.frame()?;
        assert_eq!(
            row_text(&frame)?,
            "Password:",
            "a never-echoed secret is never drawn"
        );
        assert!(pane.echo.deadline_ms().is_some(), "still tracked");
        Ok(())
    }

    #[test]
    fn a_mismatched_echo_rolls_back_every_prediction() -> Result<(), CoreError> {
        let mut pane = trusted_pane()?;
        pane.key(&typed("s"))?;
        pane.key(&typed("x"))?;

        pane.remote_echo(b"S")?;
        let frame = pane.frame()?;
        assert_eq!(row_text(&frame)?, "$ lS");
        assert!(
            !cell(&frame, 4)?.style.faint,
            "the queued `x` rolled back too"
        );
        assert_eq!(pane.echo.deadline_ms(), None);

        assert!(
            !pane.key(&typed("y"))?,
            "a rollback starts an untrusted epoch"
        );
        Ok(())
    }

    #[test]
    fn non_printable_keys_roll_back_and_are_never_predicted() -> Result<(), CoreError> {
        let mut pane = trusted_pane()?;
        pane.key(&typed("s"))?;
        assert!(
            pane.key(&named("backspace"))?,
            "rolling back a drawn prediction repaints"
        );
        assert_eq!(pane.echo.deadline_ms(), None);

        let ctrl_c = TerminalKeyInput {
            modifiers: KeyModifiers {
                control: true,
                ..KeyModifiers::default()
            },
            ..typed("c")
        };
        for input in [named("enter"), named("up"), typed("é"), ctrl_c] {
            pane.key(&input)?;
            assert_eq!(pane.echo.deadline_ms(), None, "{input:?} is not predicted");
        }
        Ok(())
    }

    #[test]
    fn alt_screen_mouse_mode_scrolled_and_low_latency_never_predict() -> Result<(), CoreError> {
        let base = remote_gate(SIMULATED_LATENCY);
        let closed = [
            PredictionGate {
                alternate_screen: true,
                ..base
            },
            PredictionGate {
                mouse_tracking: true,
                ..base
            },
            PredictionGate {
                viewport_live: false,
                ..base
            },
            remote_gate(PREDICTIVE_ECHO_THRESHOLD),
            PredictionGate {
                echo_latency: None,
                ..base
            },
        ];
        for gate in closed {
            let mut pane = trusted_pane()?;
            pane.gate = gate;
            pane.key(&typed("s"))?;
            assert_eq!(pane.echo.deadline_ms(), None, "{gate:?} must not predict");
        }
        Ok(())
    }

    #[test]
    fn real_alt_screen_from_the_vt_closes_the_gate() -> Result<(), CoreError> {
        let mut pane = LaggyPane::new(b"\x1b[?1049h\x1b[?1000h")?;
        pane.gate.alternate_screen = pane.terminal.active_screen_is_alternate()?;
        pane.gate.mouse_tracking = pane.terminal.mouse_tracking_enabled()?;
        assert!(pane.gate.alternate_screen && pane.gate.mouse_tracking);
        pane.key(&typed("q"))?;
        assert_eq!(pane.echo.deadline_ms(), None);
        Ok(())
    }

    #[test]
    fn unconfirmed_predictions_expire_and_other_sessions_drop_them() -> Result<(), CoreError> {
        let mut pane = trusted_pane()?;
        pane.key(&typed("s"))?;
        let deadline = pane
            .echo
            .deadline_ms()
            .ok_or_else(|| CoreError::backend("test", "no deadline"))?;
        assert!(!pane.echo.expire_due(deadline - 1));
        assert!(pane.echo.expire_due(deadline), "expiry repaints");
        assert_eq!(pane.echo.deadline_ms(), None);

        let mut pane = trusted_pane()?;
        pane.key(&typed("s"))?;
        let real = pane.terminal.snapshot_shared()?;
        let other = Some(SessionId::new(8));
        assert!(Arc::ptr_eq(
            &pane.echo.overlay(other, Arc::clone(&real)),
            &real
        ));
        pane.echo.reconcile(other, &real, pane.now_ms);
        assert_eq!(pane.echo.deadline_ms(), None);
        Ok(())
    }

    #[test]
    fn predictions_stop_at_the_right_margin() -> Result<(), CoreError> {
        let mut pane = LaggyPane::new(b"012345678901234567")?;
        pane.key(&typed("x"))?;
        assert!(
            pane.echo.deadline_ms().is_some(),
            "the next-to-last column is predictable"
        );
        pane.key(&typed("y"))?;
        assert_eq!(
            pane.echo.deadline_ms(),
            None,
            "the last column never confirms, so it rolls back"
        );
        Ok(())
    }

    #[test]
    fn rollback_drops_drawn_predictions_and_hides_the_next_epoch() -> Result<(), CoreError> {
        let mut pane = trusted_pane()?;
        pane.key(&typed("s"))?;
        assert!(
            pane.echo.rollback(),
            "a paste or resize repaints a drawn overlay"
        );
        assert!(!pane.echo.rollback());
        assert!(
            !pane.key(&typed("u"))?,
            "after a paste of `sudo x\\n` nothing typed is drawn"
        );
        Ok(())
    }

    #[test]
    fn needs_fresh_snapshot_only_for_the_first_predictable_key_of_a_burst() -> Result<(), CoreError>
    {
        let mut pane = trusted_pane()?;
        let closed = PredictionGate {
            echo_latency: None,
            ..pane.gate
        };
        assert!(
            !pane.echo.needs_fresh_snapshot(&typed("s"), closed),
            "local pane"
        );
        assert!(!pane.echo.needs_fresh_snapshot(&named("enter"), pane.gate));
        assert!(pane.echo.needs_fresh_snapshot(&typed("s"), pane.gate));
        pane.key(&typed("s"))?;
        assert!(
            !pane.echo.needs_fresh_snapshot(&typed("t"), pane.gate),
            "pending carries the column"
        );
        Ok(())
    }
}
