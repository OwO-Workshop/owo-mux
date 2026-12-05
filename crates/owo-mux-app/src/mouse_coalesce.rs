//! Coalesces mouse reports forwarded to mouse-capturing apps (`#404`).
//!
//! Every forwarded motion or wheel report is a PTY write, and on a remote pane a `send-keys` round
//! trip the agent repaints for. Each kind gets its own lane: the first report after a quiet frame
//! goes out at once, and later ones in the same frame fold into one pending report the caller
//! flushes at the frame boundary. Motion keeps only the latest position; wheel reports sum their
//! notches, so no scroll distance is lost. Button presses and releases never coalesce: the caller
//! flushes both lanes with `take_all` first, so the app sees the drag path before the button event.
//! The frame starts only at `mark_sent`, once bytes went out: the encoder drops same-cell motion,
//! and a dropped report must not hold back the next cell crossing. Order across the two lanes is
//! not kept; each report carries its own position, so the app sees no difference.

use owo_mux_core::{SessionId, TerminalMouseAction, TerminalMouseEvent, TerminalMouseSurface};

/// One display frame: the window holding at most one forwarded motion and one wheel write.
const MOUSE_REPORT_FRAME_MS: u64 = 16;

/// One mouse report bound for `session_id`, repeated `steps` times on the wire (1 for motion).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MouseReport {
    pub(crate) session_id: SessionId,
    pub(crate) event: TerminalMouseEvent,
    pub(crate) surface: TerminalMouseSurface,
    pub(crate) steps: usize,
}

/// Motion and wheel lanes, each forwarding at most one report per `MOUSE_REPORT_FRAME_MS`.
#[derive(Debug, Default)]
pub(crate) struct MouseReportCoalescer {
    motion: Lane,
    wheel: Lane,
}

impl MouseReportCoalescer {
    /// Returns the motion report to send now, or `None` when it waits for the frame boundary.
    pub(crate) fn offer_motion(&mut self, report: MouseReport, now_ms: u64) -> Option<MouseReport> {
        self.motion.offer(report, now_ms, |_, latest| Some(latest))
    }

    /// Returns the wheel report to send now, or `None` when it waits (or cancelled out) this frame.
    pub(crate) fn offer_wheel(&mut self, report: MouseReport, now_ms: u64) -> Option<MouseReport> {
        self.wheel.offer(report, now_ms, merge_wheel)
    }

    /// Takes the pending reports whose frame has passed, motion first.
    pub(crate) fn take_due(&mut self, now_ms: u64) -> [Option<MouseReport>; 2] {
        [self.motion.take_due(now_ms), self.wheel.take_due(now_ms)]
    }

    /// Takes every pending report regardless of frame, motion first, ahead of a button event.
    pub(crate) fn take_all(&mut self) -> [Option<MouseReport>; 2] {
        [self.motion.pending.take(), self.wheel.pending.take()]
    }

    /// Starts `report`'s lane frame at `now_ms`; call only once its bytes were written.
    pub(crate) fn mark_sent(&mut self, report: &MouseReport, now_ms: u64) {
        let lane = if report.event.action == TerminalMouseAction::Motion {
            &mut self.motion
        } else {
            &mut self.wheel
        };
        lane.last_sent_ms = Some(now_ms);
    }

    /// Earliest time a pending report becomes due, or `None` when nothing waits.
    pub(crate) fn next_flush_ms(&self) -> Option<u64> {
        [self.motion.next_flush_ms(), self.wheel.next_flush_ms()]
            .into_iter()
            .flatten()
            .min()
    }
}

/// One report kind's pending report and when it last went out.
#[derive(Debug, Default)]
struct Lane {
    pending: Option<MouseReport>,
    last_sent_ms: Option<u64>,
}

impl Lane {
    /// Whether a full frame has passed since this lane last sent.
    fn is_due(&self, now_ms: u64) -> bool {
        self.last_sent_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= MOUSE_REPORT_FRAME_MS)
    }

    /// Folds `report` into the pending one via `merge`, returning the result when the lane is due.
    fn offer(
        &mut self,
        report: MouseReport,
        now_ms: u64,
        merge: fn(MouseReport, MouseReport) -> Option<MouseReport>,
    ) -> Option<MouseReport> {
        let merged = match self.pending.take() {
            Some(pending) => merge(pending, report),
            None => Some(report),
        };
        if self.is_due(now_ms) {
            self.pending = None;
            merged
        } else {
            self.pending = merged;
            None
        }
    }

    /// Takes the pending report once the lane is due.
    fn take_due(&mut self, now_ms: u64) -> Option<MouseReport> {
        if self.is_due(now_ms) {
            self.pending.take()
        } else {
            None
        }
    }

    /// When the pending report becomes due, or `None` when nothing waits.
    fn next_flush_ms(&self) -> Option<u64> {
        self.pending?;
        Some(
            self.last_sent_ms
                .map_or(0, |last| last.saturating_add(MOUSE_REPORT_FRAME_MS)),
        )
    }
}

/// Nets `next`'s notches against `pending` at `next`'s position; a pane switch drops the old pane's notches.
fn merge_wheel(pending: MouseReport, next: MouseReport) -> Option<MouseReport> {
    if pending.session_id != next.session_id {
        return Some(next);
    }
    if pending.event.button == next.event.button {
        return Some(MouseReport {
            steps: pending.steps.saturating_add(next.steps),
            ..next
        });
    }
    // Opposite notches: the larger side keeps its direction, an exact tie scrolls nowhere.
    let (winner_button, steps) = match pending.steps.cmp(&next.steps) {
        std::cmp::Ordering::Less => (next.event.button, next.steps - pending.steps),
        std::cmp::Ordering::Greater => (pending.event.button, pending.steps - next.steps),
        std::cmp::Ordering::Equal => return None,
    };
    Some(MouseReport {
        event: TerminalMouseEvent {
            button: winner_button,
            ..next.event
        },
        steps,
        ..next
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use owo_mux_core::{KeyModifiers, TerminalCellPoint, TerminalMouseButton};

    const PANE: SessionId = SessionId::new(1);

    fn signed_steps(report: &MouseReport) -> i64 {
        let steps = i64::try_from(report.steps).unwrap_or(i64::MAX);
        match report.event.button {
            Some(TerminalMouseButton::ScrollDown) => -steps,
            _ => steps,
        }
    }

    fn report(button: Option<TerminalMouseButton>, col: u16, steps: usize) -> MouseReport {
        MouseReport {
            session_id: PANE,
            event: TerminalMouseEvent {
                action: if button.is_some() {
                    TerminalMouseAction::Press
                } else {
                    TerminalMouseAction::Motion
                },
                button,
                modifiers: KeyModifiers::default(),
                surface_x_px: f32::from(col) * 8.0,
                surface_y_px: 0.0,
                cell: TerminalCellPoint { col, row: 0 },
                any_button_pressed: false,
            },
            surface: TerminalMouseSurface::with_uniform_padding(800, 600, 8, 16, 0),
            steps,
        }
    }

    fn up(steps: usize) -> MouseReport {
        report(Some(TerminalMouseButton::ScrollUp), 0, steps)
    }

    fn down(steps: usize) -> MouseReport {
        report(Some(TerminalMouseButton::ScrollDown), 0, steps)
    }

    /// Plays the caller: marks every report it got as written.
    fn sent(
        lanes: &mut MouseReportCoalescer,
        reports: impl IntoIterator<Item = Option<MouseReport>>,
        now_ms: u64,
    ) -> Vec<MouseReport> {
        reports
            .into_iter()
            .flatten()
            .inspect(|report| lanes.mark_sent(report, now_ms))
            .collect()
    }

    fn motion(lanes: &mut MouseReportCoalescer, col: u16, now_ms: u64) -> Vec<MouseReport> {
        let offered = lanes.offer_motion(report(None, col, 1), now_ms);
        sent(lanes, [offered], now_ms)
    }

    fn wheel(
        lanes: &mut MouseReportCoalescer,
        wheel: MouseReport,
        now_ms: u64,
    ) -> Vec<MouseReport> {
        let offered = lanes.offer_wheel(wheel, now_ms);
        sent(lanes, [offered], now_ms)
    }

    fn flush_due(lanes: &mut MouseReportCoalescer, now_ms: u64) -> Vec<MouseReport> {
        let due = lanes.take_due(now_ms);
        sent(lanes, due, now_ms)
    }

    #[test]
    fn first_report_after_a_quiet_frame_sends_at_once() {
        let mut lanes = MouseReportCoalescer::default();
        assert_eq!(motion(&mut lanes, 1, 100), vec![report(None, 1, 1)]);
        assert_eq!(wheel(&mut lanes, up(2), 100), vec![up(2)]);
        assert_eq!(lanes.next_flush_ms(), None);
    }

    #[test]
    fn motion_in_one_frame_collapses_to_the_latest_position() {
        let mut lanes = MouseReportCoalescer::default();
        assert_eq!(motion(&mut lanes, 1, 100).len(), 1);
        assert_eq!(motion(&mut lanes, 2, 104), vec![]);
        assert_eq!(motion(&mut lanes, 3, 110), vec![]);
        assert_eq!(lanes.next_flush_ms(), Some(116));
        assert_eq!(flush_due(&mut lanes, 115), vec![]);
        assert_eq!(flush_due(&mut lanes, 116), vec![report(None, 3, 1)]);
        assert_eq!(lanes.next_flush_ms(), None);
    }

    #[test]
    fn a_report_that_wrote_nothing_does_not_hold_back_the_next() {
        let mut lanes = MouseReportCoalescer::default();
        // The encoder dropped this same-cell motion, so the caller never marks it sent.
        assert_eq!(
            lanes.offer_motion(report(None, 1, 1), 100),
            Some(report(None, 1, 1))
        );
        assert_eq!(motion(&mut lanes, 2, 104), vec![report(None, 2, 1)]);
        assert_eq!(motion(&mut lanes, 3, 110), vec![]);
    }

    #[test]
    fn wheel_in_one_frame_keeps_every_notch() {
        let mut lanes = MouseReportCoalescer::default();
        let mut writes = [(up(3), 100), (up(2), 102), (up(5), 108), (up(1), 114)]
            .into_iter()
            .flat_map(|(notches, now_ms)| wheel(&mut lanes, notches, now_ms))
            .collect::<Vec<_>>();
        writes.extend(flush_due(&mut lanes, 116));
        assert_eq!(writes, vec![up(3), up(8)]);
        assert_eq!(writes.iter().map(signed_steps).sum::<i64>(), 11);
    }

    #[test]
    fn opposite_wheel_notches_net_out() {
        let mut lanes = MouseReportCoalescer::default();
        assert_eq!(wheel(&mut lanes, up(1), 100).len(), 1);
        assert_eq!(wheel(&mut lanes, up(3), 101), vec![]);
        assert_eq!(wheel(&mut lanes, down(5), 102), vec![]);
        assert_eq!(flush_due(&mut lanes, 116), vec![down(2)]);
        assert_eq!(wheel(&mut lanes, up(4), 120), vec![]);
        assert_eq!(wheel(&mut lanes, down(4), 121), vec![]);
        assert_eq!(lanes.next_flush_ms(), None);
    }

    #[test]
    fn at_most_one_write_per_lane_per_frame() {
        let mut lanes = MouseReportCoalescer::default();
        let writes = (0..64u64)
            .flat_map(|now_ms| {
                let col = u16::try_from(now_ms).unwrap_or(u16::MAX);
                let mut now_writes = motion(&mut lanes, col, now_ms);
                now_writes.extend(wheel(&mut lanes, up(1), now_ms));
                now_writes.extend(flush_due(&mut lanes, now_ms));
                now_writes
                    .into_iter()
                    .map(move |report| (now_ms, report.event.button.is_some()))
            })
            .collect::<Vec<_>>();
        for wheel_lane in [false, true] {
            let times = writes
                .iter()
                .filter(|(_, is_wheel)| *is_wheel == wheel_lane)
                .map(|(now_ms, _)| *now_ms)
                .collect::<Vec<_>>();
            assert_eq!(times, vec![0, 16, 32, 48], "wheel lane: {wheel_lane}");
        }
    }

    #[test]
    fn take_all_flushes_pending_ahead_of_a_button_event() {
        let mut lanes = MouseReportCoalescer::default();
        assert_eq!(motion(&mut lanes, 1, 100).len(), 1);
        assert_eq!(wheel(&mut lanes, up(1), 100).len(), 1);
        assert_eq!(motion(&mut lanes, 4, 103), vec![]);
        assert_eq!(wheel(&mut lanes, up(2), 103), vec![]);
        let pending = lanes.take_all();
        assert_eq!(
            sent(&mut lanes, pending, 105),
            vec![report(None, 4, 1), up(2)]
        );
        assert_eq!(lanes.next_flush_ms(), None);
        assert_eq!(motion(&mut lanes, 5, 110), vec![]);
        assert_eq!(lanes.next_flush_ms(), Some(121));
    }

    #[test]
    fn a_pane_switch_drops_the_old_panes_pending_wheel() {
        let mut lanes = MouseReportCoalescer::default();
        assert_eq!(wheel(&mut lanes, up(1), 100).len(), 1);
        assert_eq!(wheel(&mut lanes, up(3), 101), vec![]);
        let other_pane = MouseReport {
            session_id: SessionId::new(2),
            ..up(2)
        };
        assert_eq!(wheel(&mut lanes, other_pane, 102), vec![]);
        assert_eq!(flush_due(&mut lanes, 116), vec![other_pane]);
    }
}
