//! Timeline: what a session was busy with in the last hours.
//!
//! It is built from the journal of status changes. Only the calculation is here: segments, the
//! time window and the scale ticks. The panel draws the timeline, in pixels or in characters.

use std::collections::HashMap;

use crate::board::Row;
use crate::model::{Status, View};
use crate::store::JournalEvent;
use crate::text;

/// What the session is busy with on a timeline segment. The order of the variants is the order
/// of importance: when several segments fall into one slot of the timeline, the most important
/// one is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    /// The session is open, with no tasks.
    Idle,
    /// The turn is over, the result is not accepted.
    Done,
    /// Listed as working, but silent.
    Quiet,
    /// A turn is running.
    Working,
    /// The turn broke off: an error, or the session was closed in the middle of work.
    Error,
    /// The agent waits for a person.
    Waiting,
}

/// A timeline segment: from what time to what time the session was in one state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Segment {
    /// Start, unix seconds.
    pub from: i64,
    /// End, unix seconds.
    pub to: i64,
    /// The state on the segment.
    pub phase: Phase,
}

/// The time window that the timeline shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Window {
    /// Left edge, unix seconds.
    pub start: i64,
    /// Window length in seconds.
    pub span: i64,
}

impl Window {
    /// The window of length `span` that contains the moment `now`, for a timeline of `slots`
    /// slots.
    ///
    /// The right edge is rounded to a whole slot: all segments shift at the same time, once per
    /// slot, and the picture does not have to be redrawn every second.
    pub fn ending_at(now: i64, span: i64, slots: usize) -> Window {
        let span = span.max(1);
        let step = (span / slots.max(1) as i64).max(1);
        let end = now.div_euclid(step) * step + step;
        Window {
            start: end - span,
            span,
        }
    }

    /// The right edge of the window.
    pub fn end(&self) -> i64 {
        self.start + self.span
    }

    /// The index of the slot that the moment `ts` falls into, on a timeline of `slots` slots.
    /// For moments outside the window the index falls outside the timeline.
    pub fn slot(&self, ts: i64, slots: usize) -> i64 {
        ((ts - self.start) * slots as i64).div_euclid(self.span)
    }

    /// The step of the scale ticks in seconds: from five minutes for a half-hour window
    /// to four hours for a day-long one.
    pub fn tick_step(&self) -> i64 {
        const STEPS: [(i64, i64); 5] = [
            (1_800, 300),
            (3_600, 600),
            (10_800, 1_800),
            (21_600, 3_600),
            (43_200, 7_200),
        ];
        STEPS
            .iter()
            .find(|(span, _)| self.span <= *span)
            .map_or(14_400, |(_, step)| *step)
    }

    /// The moments of the scale ticks inside the window. The ticks stand on round local time;
    /// `utc_offset` is the offset of local time from UTC in seconds.
    pub fn ticks(&self, utc_offset: i64) -> Vec<i64> {
        self.marks(self.tick_step(), utc_offset)
    }

    /// The moments inside the window that are multiples of `step` seconds in local time.
    pub fn marks(&self, step: i64, utc_offset: i64) -> Vec<i64> {
        let step = step.max(1);
        let first = (self.start + utc_offset).div_euclid(step) * step + step - utc_offset;
        (0..)
            .map(|index| first + index * step)
            .take_while(|mark| *mark < self.end())
            .collect()
    }

    /// The step of the scale labels for a timeline of `cells` character cells: the smallest round
    /// step at which labels like `17:00` do not run together and fall on ticks.
    pub fn label_step(&self, cells: usize) -> i64 {
        const STEPS: [i64; 9] = [
            300, 600, 1_800, 3_600, 7_200, 10_800, 14_400, 21_600, 43_200,
        ];
        // A label needs seven cells: five digits with the colon, and a gap.
        let needed = 7 * self.span / cells.max(1) as i64;
        let tick = self.tick_step();
        STEPS
            .iter()
            .copied()
            .find(|step| *step >= needed && step % tick == 0)
            .unwrap_or(86_400)
    }
}

/// The status changes of all sessions from the journal, grouped by session.
#[derive(Clone, Debug, Default)]
pub struct History {
    /// The key is the agent and the session id; the value is the change moments and the new
    /// statuses, in order.
    changes: HashMap<String, Vec<(i64, String)>>,
}

impl History {
    /// Groups the journal entries by session.
    pub fn from_events(events: &[JournalEvent]) -> Self {
        let mut changes: HashMap<String, Vec<(i64, String)>> = HashMap::new();
        for event in events {
            changes
                .entry(format!("{}-{}", event.agent, event.sid))
                .or_default()
                .push((event.ts, event.to.clone()));
        }
        History { changes }
    }

    /// The timeline segments for a board row, from old to new. The timeline ends at the moment
    /// `now`, and for an accepted session at the moment of acceptance.
    pub fn lane(&self, row: &Row, now: i64) -> Vec<Segment> {
        let s = &row.session;
        let points = match self.changes.get(&row.key()) {
            Some(changes) if !changes.is_empty() => journal_points(changes),
            _ => session_points(row),
        };
        let end = if s.accepted {
            s.accepted_at.unwrap_or(s.updated).min(now)
        } else {
            now
        };
        let mut lane = Vec::new();
        for (index, (from, phase)) in points.iter().enumerate() {
            let to = points.get(index + 1).map_or(end, |next| next.0).min(end);
            if let Some(phase) = phase
                && to > *from
            {
                lane.push(Segment {
                    from: *from,
                    to,
                    phase: *phase,
                });
            }
        }
        // Silence does not get into the journal: it is known only from the time of the last
        // event. A session that has a running command is not silent but working.
        if matches!(row.view, View::Quiet | View::Stuck)
            && let Some(last) = lane.last_mut()
            && last.phase == Phase::Working
            && s.updated > last.from
            && s.updated < last.to
        {
            let quiet = Segment {
                from: s.updated,
                to: last.to,
                phase: Phase::Quiet,
            };
            last.to = s.updated;
            lane.push(quiet);
        }
        lane
    }
}

/// The points of state change from the journal: the moment and the state that begins at that
/// moment. `None`: the session is gone and there is nothing to wait for from it.
fn journal_points(changes: &[(i64, String)]) -> Vec<(i64, Option<Phase>)> {
    let mut current = None;
    changes
        .iter()
        .map(|(ts, to)| {
            current = match to.as_str() {
                "idle" => Some(Phase::Idle),
                "working" => Some(Phase::Working),
                "waiting" => Some(Phase::Waiting),
                "done" => Some(Phase::Done),
                "error" => Some(Phase::Error),
                // Closing in the middle of work is a break; a finished turn that is not
                // accepted keeps waiting for acceptance.
                "ended" => match current {
                    Some(Phase::Working | Phase::Waiting | Phase::Quiet) => Some(Phase::Error),
                    Some(Phase::Idle) | None => None,
                    kept => kept,
                },
                _ => current,
            };
            (*ts, current)
        })
        .collect()
}

/// The points of state change for a session that is not in the journal: from the times in its
/// file.
fn session_points(row: &Row) -> Vec<(i64, Option<Phase>)> {
    let s = &row.session;
    let mut points = vec![(s.started, Some(Phase::Idle))];
    if let Some(turn) = s.turn_started {
        points.push((turn, Some(Phase::Working)));
    }
    let last = match s.status {
        Status::Done => Some((s.done_at.unwrap_or(s.updated), Phase::Done)),
        Status::Waiting => Some((s.updated, Phase::Waiting)),
        Status::Error => Some((s.updated, Phase::Error)),
        Status::Working if s.ended => Some((s.updated, Phase::Error)),
        Status::Working | Status::Idle => None,
    };
    if let Some((ts, phase)) = last {
        points.push((ts, Some(phase)));
    }
    points.sort_by_key(|point| point.0);
    points
}

/// The length of the timeline window in words: `30m`, `3h`, `24h`.
pub fn span_label(span: i64) -> String {
    if span < 3_600 {
        text::minutes(span / 60)
    } else {
        text::hours(span / 3_600)
    }
}

/// The most important state in each of the `slots` slots of the timeline. This is how the
/// timeline is drawn in characters: one slot is one character cell.
pub fn slots(lane: &[Segment], window: Window, slots: usize) -> Vec<Option<Phase>> {
    let mut out = vec![None; slots];
    for segment in lane {
        let first = window.slot(segment.from, slots).max(0);
        // A segment takes the slot it ends in only if it has entered it.
        let last = window.slot(segment.to - 1, slots).min(slots as i64 - 1);
        for slot in first..=last {
            let cell = &mut out[slot as usize];
            *cell = (*cell).max(Some(segment.phase));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::model::Session;

    fn row(status: Status) -> Row {
        let session = Session {
            agent: "claude".to_string(),
            session_id: "s1".to_string(),
            status,
            started: 1_000,
            updated: 5_000,
            ..Session::default()
        };
        Row::new(PathBuf::from("/nonexistent/s1.json"), session, 5_000, 30)
    }

    fn history(changes: &[(i64, &str)]) -> History {
        let events: Vec<JournalEvent> = changes
            .iter()
            .map(|(ts, to)| JournalEvent {
                ts: *ts,
                agent: "claude".to_string(),
                sid: "s1".to_string(),
                to: to.to_string(),
                ..JournalEvent::default()
            })
            .collect();
        History::from_events(&events)
    }

    fn segment(from: i64, to: i64, phase: Phase) -> Segment {
        Segment { from, to, phase }
    }

    #[test]
    fn journal_becomes_segments() {
        let history = history(&[
            (1_000, "working"),
            (1_600, "waiting"),
            (1_900, "working"),
            (2_500, "done"),
        ]);
        assert_eq!(
            history.lane(&row(Status::Done), 5_000),
            [
                segment(1_000, 1_600, Phase::Working),
                segment(1_600, 1_900, Phase::Waiting),
                segment(1_900, 2_500, Phase::Working),
                segment(2_500, 5_000, Phase::Done),
            ]
        );
    }

    #[test]
    fn accepted_result_ends_the_lane() {
        let history = history(&[(1_000, "working"), (2_500, "done")]);
        let mut accepted = row(Status::Done);
        accepted.session.accepted = true;
        accepted.session.accepted_at = Some(3_000);
        assert_eq!(
            history.lane(&accepted, 5_000).last(),
            Some(&segment(2_500, 3_000, Phase::Done))
        );
    }

    #[test]
    fn closing_mid_turn_is_a_break_and_a_finished_turn_still_waits() {
        let broken = history(&[(1_000, "working"), (2_000, "ended")]);
        assert_eq!(
            broken.lane(&row(Status::Working), 5_000),
            [
                segment(1_000, 2_000, Phase::Working),
                segment(2_000, 5_000, Phase::Error)
            ]
        );
        let finished = history(&[(1_000, "working"), (2_000, "done"), (2_100, "ended")]);
        assert_eq!(
            finished.lane(&row(Status::Done), 5_000),
            [
                segment(1_000, 2_000, Phase::Working),
                segment(2_000, 2_100, Phase::Done),
                segment(2_100, 5_000, Phase::Done)
            ]
        );
        let unused = history(&[(1_000, "idle"), (2_000, "ended")]);
        assert_eq!(
            unused.lane(&row(Status::Idle), 5_000),
            [segment(1_000, 2_000, Phase::Idle)]
        );
    }

    #[test]
    fn silence_is_taken_from_the_last_event_time() {
        let history = history(&[(1_000, "working")]);
        let mut quiet = row(Status::Working);
        quiet.session.updated = 2_000;
        quiet.view = View::Quiet;
        assert_eq!(
            history.lane(&quiet, 5_000),
            [
                segment(1_000, 2_000, Phase::Working),
                segment(2_000, 5_000, Phase::Quiet)
            ]
        );
    }

    #[test]
    fn session_missing_from_the_journal_uses_its_own_times() {
        let mut done = row(Status::Done);
        done.session.turn_started = Some(2_000);
        done.session.done_at = Some(4_000);
        assert_eq!(
            History::default().lane(&done, 5_000),
            [
                segment(1_000, 2_000, Phase::Idle),
                segment(2_000, 4_000, Phase::Working),
                segment(4_000, 5_000, Phase::Done)
            ]
        );
    }

    #[test]
    fn window_moves_in_whole_slots() {
        // An hour in 60 slots: a slot is a minute, the window edge is on the minute boundary
        // after `now`.
        let window = Window::ending_at(10_030, 3_600, 60);
        assert_eq!(window.end(), 10_080);
        assert_eq!(Window::ending_at(10_079, 3_600, 60), window);
        assert_ne!(Window::ending_at(10_080, 3_600, 60), window);
        assert_eq!(window.slot(window.start, 60), 0);
        assert_eq!(window.slot(10_030, 60), 59);
        assert_eq!(window.slot(window.start - 1, 60), -1);
    }

    #[test]
    fn ticks_stand_on_round_local_time() {
        // A three-hour window, local time UTC+2: ticks every half hour of local time.
        let window = Window {
            start: 1_794_664_000,
            span: 10_800,
        };
        let ticks = window.ticks(7_200);
        assert_eq!(ticks.len(), 6);
        assert!(ticks.iter().all(|tick| (tick + 7_200) % 1_800 == 0));
        assert!(ticks[0] > window.start && ticks[5] < window.end());
        assert_eq!(
            Window {
                start: 0,
                span: 86_400
            }
            .tick_step(),
            14_400
        );
        // On 33 cells three hours are labelled by the hour, on 120 by the half hour.
        assert_eq!(window.label_step(33), 3_600);
        assert_eq!(window.label_step(120), 1_800);
        assert_eq!(window.marks(3_600, 7_200).len(), 3);
    }

    #[test]
    fn slots_keep_the_most_important_phase() {
        let window = Window {
            start: 0,
            span: 100,
        };
        let lane = [
            segment(0, 35, Phase::Working),
            segment(35, 38, Phase::Waiting),
            segment(38, 60, Phase::Working),
            segment(60, 80, Phase::Done),
        ];
        let work = Some(Phase::Working);
        let done = Some(Phase::Done);
        assert_eq!(
            slots(&lane, window, 10),
            [
                work,
                work,
                work,
                Some(Phase::Waiting),
                work,
                work,
                done,
                done,
                None,
                None
            ]
        );
        // A segment before the start of the window and after its end is cut at the edges of
        // the timeline.
        let wide = [segment(-50, 500, Phase::Idle)];
        assert_eq!(slots(&wide, window, 4), [Some(Phase::Idle); 4]);
        assert_eq!(
            slots(&[segment(-50, -10, Phase::Idle)], window, 4),
            [None; 4]
        );
    }
}
