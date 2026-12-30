//! Absolute wall-clock deadline of an in-process automatic admission attempt.
//! UTC instants are never reconstructed from a painted HH:MM. The injected
//! offset is sampled at both instants so local midnight and DST are explicit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Opening {
    pub unix: i64,
    observed: i64,
    window: (u16, u16),
    offsets: (i32, i32),
}

fn civil(unix: i64, offset: i32) -> Option<(u16, i64)> {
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
        let (at, sec) = civil(now, offset)?;
        if inside(window, at) { return None; }
        let delay = i64::from((1440 + from - at) % 1440) * 60 - sec;
        let mut due = now.checked_add(delay)?;
        let mut future = offset_at(due)?;
        if future != offset {
            // The UTC offset changes before the nominal opening. Walk real minutes on
            // this exceptional path: a spring gap need not contain the nominal hour;
            // a repeated fall hour must select the first actually permitted instant.
            due = now.checked_add(60 - sec)?;
            let limit = now.checked_add(2 * 86_400)?;
            loop {
                future = offset_at(due)?;
                if inside(window, civil(due, future)?.0) { break; }
                due = due.checked_add(60)?;
                if due > limit { return None; }
            }
        }
        Some(Self { unix: due, observed: now, window, offsets: (offset, future) })
    }

    pub(super) fn current(&self, now: i64, window: (u16, u16), offset_at: impl Fn(i64) -> Option<i32>) -> bool {
        now >= self.observed && now < self.unix && self.window == window
            && offset_at(now) == Some(self.offsets.0) && offset_at(self.unix) == Some(self.offsets.1)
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
    fn spring_gap_and_repeated_hour_are_actual_utc_instants() {
        let spring = |u| Some(if u < 2 * H { 0 } else { 3600 });
        assert_eq!(Opening::next(H, (120, 240), spring).unwrap().unix, 2 * H);
        let fall = |u| Some(if u < 2 * H { 3600 } else { 0 });
        assert_eq!(Opening::next(0, (120, 180), fall).unwrap().unix, H);
        assert_eq!(Opening::next(H, (180, 240), fall).unwrap().unix, 3 * H);
    }
}
