//! Absolute wall-clock deadline of an in-process automatic admission attempt.
//! UTC instants are never reconstructed from a painted HH:MM. The injected
//! offset is sampled at both instants so local midnight and DST are explicit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OffsetChange {
    unix: i64,
    before: i32,
    after: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Opening {
    pub unix: i64,
    observed: i64,
    window: (u16, u16),
    offsets: (i32, i32),
    // A new time zone can have the same offsets now and at the booking but
    // a different transition time between them. Keep the discontinuity that
    // established the first allowed instant, not just the two endpoints.
    transition: Option<OffsetChange>,
}

fn civil(unix: i64, offset: i32) -> Option<(u16, i64)> {
    if !(-86_400..86_400).contains(&offset) { return None; }
    let seconds = unix.checked_add(i64::from(offset))?.rem_euclid(86_400);
    Some(((seconds / 60) as u16, seconds % 60))
}

fn inside((from, to): (u16, u16), minute: u16) -> bool {
    if from < to { from <= minute && minute < to } else { minute >= from || minute < to }
}

impl Opening {
    pub(super) fn next(now: i64, window: (u16, u16), offset_at: impl Fn(i64) -> Option<i32>) -> Option<Self> {
        let (from, to) = window;
        if from >= 1440 || to >= 1440 || from == to { return None; }
        let offset = offset_at(now)?;
        if inside(window, civil(now, offset)?.0) { return None; }

        // Walk real local-minute boundaries, not an HH:MM inversion. This
        // visits both occurrences of a fall hour, and skips a nonexistent
        // spring hour even if it removes the entire eligible window. The
        // bound is two days; only a new booking pays this walk, not each paint.
        let limit = now.checked_add(2 * 86_400)?;
        let mut due = now;
        let mut future = offset;
        let mut transition = None;
        while due < limit {
            let (_, sec) = civil(due, future)?;
            let boundary = due.checked_add(60 - sec)?.min(limit);
            let next = offset_at(boundary)?;
            if next != future {
                // Offset changes need not be on a local-minute boundary.
                // Find the first real second with the changed offset; the
                // jump itself can be the start of an otherwise missing hour.
                let change = (due.checked_add(1)?..=boundary)
                    .find_map(|unix| match offset_at(unix) {
                        Some(value) if value == future => None,
                        value => Some((unix, value)),
                    })?;
                let (unix, after) = (change.0, change.1?);
                // Normal civil-zone transitions are separated by days or
                // months. Multiple discontinuities in this short horizon
                // would require a stronger receipt; fail closed instead of
                // publishing a booking that we cannot keep current.
                if transition.is_some() { return None; }
                transition = Some(OffsetChange { unix, before: future, after });
                due = unix;
                future = after;
            } else {
                due = boundary;
                future = next;
            }
            if inside(window, civil(due, future)?.0) {
                return Some(Self { unix: due, observed: now, window, offsets: (offset, future), transition });
            }
        }
        None
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn expected_offset(&self) -> i32 { self.offsets.1 }

    pub(super) fn current(&self, now: i64, window: (u16, u16), offset_at: impl Fn(i64) -> Option<i32>) -> bool {
        now >= self.observed && now < self.unix && self.window == window
            && offset_at(now) == Some(self.offsets.0) && offset_at(self.unix) == Some(self.offsets.1)
            && self.transition.is_none_or(|change| {
                change.unix.checked_sub(1).and_then(&offset_at) == Some(change.before)
                    && offset_at(change.unix) == Some(change.after)
            })
            && civil(now, self.offsets.0).is_some_and(|(m, _)| !inside(window, m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const H: i64 = 3600;
    #[test]
    fn overnight_and_exact_half_open_boundaries() {
        let win = (22 * 60, 6 * 60);
        let utc = |_| Some(0);
        assert!(Opening::next(24 * H - 1, win, utc).is_none());
        assert!(Opening::next(24 * H + 5 * H + 3599, win, utc).is_none());
        let p = Opening::next(24 * H + 6 * H, win, utc).unwrap();
        assert_eq!(p.unix, 46 * H);
        assert!(p.current(46 * H - 1, win, utc));
        assert!(!p.current(46 * H, win, utc));
        assert!(!p.current(29 * H, win, utc));
        let tomorrow = Opening::next(23 * H + 31, (60, 6 * 60), utc).unwrap();
        assert_eq!(tomorrow.unix, 25 * H);
    }
    #[test]
    fn timezone_edit_window_edit_disabled_or_missing_clock() {
        let win = (22 * 60, 6 * 60);
        let p = Opening::next(8 * H, win, |_| Some(0)).unwrap();
        let east = |_| Some(3 * 3600);
        assert!(!p.current(9 * H, win, east));
        assert_eq!(Opening::next(9 * H, win, east).unwrap().unix, 19 * H);
        assert!(!p.current(9 * H, (20 * 60, 6 * 60), |_| Some(0)));
        assert!(Opening::next(9 * H, (0, 0), east).is_none());
        assert!(Opening::next(9 * H, win, |_| None).is_none());
    }
    #[test]
    fn monday_window_can_reopen_on_fold_without_reusing_sundays_booking() {
        const MON: i64 = 4 * 24 * H; // 1970-01-05 UTC
        let win = (75, 120);
        let transition = MON + 90 * 60;
        // Fall from Monday 02:30 to 01:30. Observe the boundary between
        // the first half-open occurrence and the reopened part of the window.
        let fold = |unix| Some(if unix < transition { 3600 } else { 0 });
        let sunday = Opening::next(MON - 2 * H, win, fold).unwrap();
        assert_eq!(sunday.unix, MON + 15 * 60);
        let now = MON + H; // first local 02:00, exactly closed
        assert!(!sunday.current(now, win, fold));
        let repeated = Opening::next(now, win, fold).unwrap();
        assert_eq!(repeated.unix, transition);
        assert!(repeated.current(transition - 1, win, fold));
        assert!(!repeated.current(transition, win, fold));
        assert!(Opening::next(transition, win, fold).is_none());
        let tuesday = Opening::next(MON + 2 * H, win, fold).unwrap();
        assert_eq!(tuesday.unix, MON + 24 * H + 75 * 60);
    }

    #[test]
    fn m28y_missing_entire_spring_window_and_subminute_jump() {
        let transition = 2 * H + 17;
        let change = |u| Some(if u < transition { 0 } else { 1800 });
        let opens = Opening::next(H, (150, 180), change).unwrap();
        assert_eq!(opens.unix, transition);
        assert!(opens.current(transition - 1, (150, 180), change));
        assert!(Opening::next(transition, (150, 180), change).is_none());

        let spring = |u| Some(if u < 2 * H { 0 } else { 3600 });
        // The entire interval 02:15–02:30 is missing on this civil day.
        let tomorrow = Opening::next(H, (135, 150), spring).unwrap();
        assert_eq!(tomorrow.unix, 25 * H + 15 * 60);
        assert!(tomorrow.current(2 * H - 1, (135, 150), spring));
        assert!(!tomorrow.current(2 * H, (135, 150), spring));
        assert_eq!(Opening::next(2 * H, (135, 150), spring).unwrap().unix, tomorrow.unix);
    }

    #[test]
    fn m28y_timezone_rules_with_same_endpoints_revoke_old_transition() {
        let win = (150, 240);
        let old = |u| Some(if u < 2 * H + 1700 { 0 } else { 3600 });
        let new = |u| Some(if u < 2 * H { 0 } else { 3600 });
        // Both zones agree at the observed instant and old booked instant.
        let plan = Opening::next(H, win, old).unwrap();
        assert_eq!(plan.unix, 2 * H + 1700);
        assert_eq!(old(H), new(H));
        assert_eq!(old(plan.unix), new(plan.unix));
        assert!(!plan.current(H + 60, win, new));
        assert_eq!(Opening::next(H + 60, win, new).unwrap().unix, 2 * H);
        let unavailable = |u| if u == H + 60 { None } else { old(u) };
        assert!(Opening::next(H, win, unavailable).is_none());
    }

    #[test]
    fn spring_gap_and_repeated_hour_are_actual_utc_instants() {
        let spring = |u| Some(if u < 2 * H { 0 } else { 3600 });
        assert_eq!(Opening::next(H, (120, 240), spring).unwrap().unix, 2 * H);
        let fall = |u| Some(if u < 2 * H { 3600 } else { 0 });
        assert_eq!(Opening::next(0, (120, 180), fall).unwrap().unix, H);
        assert_eq!(Opening::next(H, (180, 240), fall).unwrap().unix, 3 * H);
    }

    #[test]
    fn midnight_fold_ends_the_first_reconnect_reservation_before_the_repeat() {
        use crate::{HeldReconnectOutcome as Outcome, Link, ReconnectSweep};
        use super::super::{HeldReopening, HeldReopeningPhase::*, reconnect_admission_at};
        use super::super::super::{LocalClockTime, ScheduleWindow, ThrottlePolicy};

        // The offset falls at local 00:00:30 to the previous date, 23:00:30.
        // It closes [23:59, 00:01) at the actual jump, not at local 00:01.
        const DAY: i64 = 24 * H;
        let opening = DAY - H - 60;
        let fold_at = DAY - H + 30;
        let repeated_opening = DAY - 60;
        let refused = opening - 1;
        let fold = |unix| Some(if unix < fold_at { 3600 } else { 0 });
        let revised_fold = |unix| Some(if unix < fold_at - 10 { 3600 } else { 0 });
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::new(
                LocalClockTime::new(23, 59), LocalClockTime::new(0, 1),
            )),
            ..Default::default()
        };
        let revision = 4;
        let Outcome::WindowNotCommitted(first) = reconnect_admission_at(
            &policy, revision, None, Some(refused), fold,
            || panic!("closed probe must not write"),
        ).unwrap_err() else { panic!("expected the actual next window") };

        let phase = |at| move |window: HeldReopening| window.phase(&policy, revision, at, fold);
        assert_eq!(phase(refused)(first), Waiting);
        assert_eq!(phase(opening)(first), Open);
        assert_eq!(phase(fold_at - 1)(first), Open);
        assert_eq!(phase(fold_at)(first), Expired, "cut off at the offset jump");
        assert_eq!(phase(repeated_opening)(first), Expired, "cannot spend the first reservation in the repeat");
        assert_eq!(first.phase(&policy, revision, opening, revised_fold), Expired,
            "same opening with a different closing discontinuity is not the same interval");
        let later = HeldReopening::next(&policy, revision, fold_at, fold).unwrap();
        assert_eq!(phase(repeated_opening - 1)(later), Waiting);
        assert_eq!(phase(repeated_opening)(later), Open);

        let (owner, login, visit, generation) = (12, 4, 2, 9);
        let mut sweep = ReconnectSweep::default();
        sweep.link(owner, Link::Online, None, None, []);
        sweep.link(owner, Link::Reconnecting { attempt: 1, retry_in: 1 }, None, None, []);
        sweep.link(owner, Link::Online, None, Some(generation), [41, 42]);
        sweep.logged_in(owner, Some(generation));
        for ticket in [41, 42] {
            let issue = sweep.issue(owner, login, visit, |_| true, phase(refused)).unwrap();
            assert_eq!(issue.ticket, ticket);
            sweep.receive(issue, Outcome::WindowNotCommitted(first));
        }
        assert!(sweep.issue(owner, login, visit, |key| key == 41, phase(refused)).is_none());
        let issue = sweep.issue(owner, login, visit, |_| true, phase(opening)).unwrap();
        assert_eq!(issue.ticket, 41, "cancelled sibling may not return");
        assert!(sweep.issue(owner, login, visit, |_| true, phase(opening)).is_none());
        let mut writes = 0;
        assert_eq!(reconnect_admission_at(
            &policy, revision, issue.reopening, Some(opening), fold, || writes += 1,
        ), Ok(()));
        sweep.receive(issue, Outcome::Settled);
        assert!(sweep.issue(owner, login, visit, |_| true, phase(repeated_opening)).is_none());
        assert_eq!(writes, 1);
    }

    #[test]
    fn midnight_gap_landing_at_the_exclusive_end_waits_for_the_next_day() {
        const DAY: i64 = 24 * H;
        let jump_at = DAY - 1817;
        let offset = |unix| Some(if unix < jump_at { -1800 } else { 1817 });
        let next_day_opening = 2 * DAY - 60 - 1817;
        let window = (23 * 60 + 59, 0);

        // Local midnight itself is excluded: the jump skips the entire
        // 23:59–00:00 window instead of granting admission on the wrong day.
        let booked = Opening::next(jump_at - 1, window, offset).unwrap();
        assert_eq!(booked.unix, next_day_opening);
        assert!(booked.current(jump_at - 1, window, offset));
        assert!(!booked.current(jump_at, window, offset));
        let refreshed = Opening::next(jump_at, window, offset).unwrap();
        assert_eq!(refreshed.unix, next_day_opening);
        assert!(refreshed.current(next_day_opening - 1, window, offset));
        assert!(!refreshed.current(next_day_opening, window, offset));
        assert!(Opening::next(next_day_opening, window, offset).is_none());
        assert!(Opening::next(jump_at - 1, window, |_| Some(86_400)).is_none());
        assert!(Opening::next(i64::MAX - 60, window, |_| Some(0)).is_none());
    }
}
