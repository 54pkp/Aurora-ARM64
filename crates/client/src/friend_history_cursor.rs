//! Ephemeral, single-reader paging for authorized 1:1 history.
//! A boundary is minted only by a successful server page on this visit.
//! There is no message content, storage or network capability in these types.
pub type Cursor = (u32, u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Read {
    pub(crate) owner: u64,
    pub(crate) epoch: u64,
    pub(crate) friend: u64,
    pub(crate) serial: u64,
    pub(crate) before: Option<Cursor>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frontier {
    read: Read,
    cursor: Cursor,
    more: bool,
}

#[derive(Clone, Default, Debug)]
pub(crate) struct Window {
    pending: Option<Read>,
    frontier: Option<Frontier>,
    failure: Option<u64>,
    last: u64,
    seen: Option<Read>,
}

impl Window {
    pub(crate) fn identity(&self) -> Option<(u64, u64, u64)> {
        self.seen.map(|r| (r.owner, r.epoch, r.friend))
    }
    pub(crate) fn view(&self) -> (Option<Cursor>, bool, Option<u64>) {
        (
            self.frontier.map(|f| f.cursor),
            self.frontier.is_some_and(|f| f.more),
            self.failure,
        )
    }
    pub(crate) fn revision(&self) -> Option<u64> {
        self.frontier.map(|f| f.read.serial)
    }
    pub(crate) fn at(&self, cursor: Cursor) -> Option<Frontier> {
        self.frontier.filter(|f| f.more && f.cursor == cursor)
    }
    pub(crate) fn recent(
        &mut self,
        owner: u64,
        epoch: u64,
        friend: u64,
        serial: u64,
    ) -> Option<Read> {
        if owner == 0 || epoch == 0 || friend == 0 || friend == owner || serial <= self.last {
            return None;
        }
        let read = Read {
            owner,
            epoch,
            friend,
            serial,
            before: None,
        };
        self.frontier = None;
        self.begin(read);
        Some(read)
    }
    fn begin(&mut self, read: Read) {
        self.seen = Some(read);
        self.pending = Some(read);
        self.failure = None;
        self.last = read.serial;
    }
    pub(crate) fn older(&mut self, frontier: Frontier, serial: u64) -> Option<Read> {
        if self.frontier != Some(frontier) || !frontier.more || serial <= self.last {
            return None;
        }
        let read = Read {
            before: Some(frontier.cursor),
            serial,
            ..frontier.read
        };
        self.begin(read);
        Some(read)
    }
    pub(crate) fn observe(&mut self, read: Read) -> bool {
        if let Some(key) = read.before {
            let Some(frontier) = self.at(key) else {
                return false;
            };
            if (read.owner, read.epoch, read.friend)
                != (
                    frontier.read.owner,
                    frontier.read.epoch,
                    frontier.read.friend,
                )
            {
                return false;
            }
            self.older(frontier, read.serial) == Some(read)
        } else {
            self.recent(read.owner, read.epoch, read.friend, read.serial) == Some(read)
        }
    }
    pub(crate) fn pending(&self, read: Read) -> bool {
        self.pending == Some(read)
    }
    // None = stale receipt. Some(false) = explicit failure, same frontier may be retried.
    pub(crate) fn finish(
        &mut self,
        read: Read,
        oldest: Option<Cursor>,
        more: bool,
        ok: bool,
    ) -> Option<bool> {
        if !self.pending(read) {
            return None;
        }
        self.pending = None;
        if !ok
            || (more && oldest.is_none())
            || read.before.zip(oldest).is_some_and(|(old, new)| new >= old)
        {
            self.failure = Some(read.serial);
            return Some(false);
        }
        self.frontier = oldest
            .or(read.before)
            .map(|cursor| Frontier { read, cursor, more });
        self.failure = None;
        Some(true)
    }
}

// The desktop test is a separate crate. Keep Window and all arbitrary
// receipt constructors private, even in the dev-dependency configuration.
// Only the two pages of the offline picker-return trace are available.
#[cfg(feature = "desktop-chat-roster-test")]
#[doc(hidden)]
#[derive(Default)]
pub struct DesktopPickerTrace(Window);

#[cfg(feature = "desktop-chat-roster-test")]
impl DesktopPickerTrace {
    pub fn recent(&mut self) -> Read {
        self.0
            .recent(76_561_000_000_000_041, 17, 76_561_000_000_000_042, 1)
            .expect("initial synthetic picker read")
    }

    pub fn accept_recent(&mut self, read: Read) {
        assert_eq!((read.serial, read.before), (1, None));
        assert_eq!(self.0.finish(read, Some((100, 0)), true, true), Some(true));
    }

    pub fn older(&mut self, frontier: Frontier) -> Read {
        self.0.older(frontier, 2).expect("same synthetic picker frontier")
    }

    pub fn accept_older(&mut self, read: Read) {
        assert_eq!((read.serial, read.before), (2, Some((100, 0))));
        assert_eq!(self.0.finish(read, Some((99, 0)), false, true), Some(true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_second_overlap_empty_retry_and_replaced_tickets() {
        let mut a = Window::default();
        let mut ui = Window::default();
        let first = a.recent(10, 4, 20, 1).unwrap();
        assert!(ui.observe(first));
        for w in [&mut a, &mut ui] {
            assert_eq!(w.finish(first, Some((27, 5)), true, true), Some(true));
        }
        let first_page = ui.at((27, 5)).unwrap();
        let old = a.older(first_page, 2).unwrap();
        assert!(ui.observe(old));
        let retry = a.older(first_page, 3).unwrap();
        assert!(ui.observe(retry));
        for w in [&mut a, &mut ui] {
            assert_eq!(w.finish(old, Some((10, 0)), false, true), None);
            assert_eq!(w.finish(retry, None, true, true), Some(false)); // duplicate-only/nonadvancing
            assert_eq!(w.at((27, 5)), Some(first_page));
        }
        let r = a.older(first_page, 4).unwrap();
        assert!(ui.observe(r));
        for w in [&mut a, &mut ui] {
            assert_eq!(w.finish(r, Some((27, 0)), true, true), Some(true));
        }
        assert!(a.older(first_page, 5).is_none());
        let r = a.older(ui.at((27, 0)).unwrap(), 5).unwrap();
        assert!(ui.observe(r));
        for w in [&mut a, &mut ui] {
            assert_eq!(w.finish(r, None, false, true), Some(true));
            assert_eq!(w.view(), (Some((27, 0)), false, None));
        }
    }
    #[test]
    fn refresh_or_revocation_does_not_reauthorize_a_delayed_reply() {
        let mut w = Window::default();
        let a = w.recent(10, 4, 20, 1).unwrap();
        let b = w.recent(10, 4, 21, 2).unwrap();
        assert_eq!(w.finish(a, Some((4, 0)), true, true), None);
        assert_eq!(w.finish(b, Some((7, 1)), true, true), Some(true));
        let old = w.at((7, 1)).unwrap();
        let r = w.older(old, 3).unwrap();
        w = Window::default();
        assert_eq!(w.finish(r, Some((3, 0)), true, true), None);
        assert!(w.older(old, 4).is_none());
        let next = w.recent(10, 5, 21, 5).unwrap();
        assert!(w.finish(next, Some((7, 1)), true, true).unwrap());
        assert!(w.older(old, 6).is_none());
        assert!(w.recent(10, 5, 10, 7).is_none());
    }

    #[test]
    fn m44d_refresh_at_same_cut_does_not_revive_a_stale_receipt_or_skip_an_older_page() {
        let (mut actor, mut view) = (Window::default(), Window::default());
        let cut = (50, 7);
        let first = actor.recent(10, 4, 20, 1).unwrap();
        assert!(view.observe(first));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(first, Some(cut), true, true), Some(true));
        }
        let obsolete_frontier = view.at(cut).unwrap();
        let obsolete_page = actor.older(obsolete_frontier, 2).unwrap();
        assert!(view.observe(obsolete_page));

        // A new recent read ends the old visit even if the server reports the same cut.
        let refresh = actor.recent(10, 4, 20, 3).unwrap();
        assert!(view.observe(refresh));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(obsolete_page, Some((50, 6)), false, true), None);
            assert!(w.pending(refresh));
            assert_eq!(w.finish(refresh, Some(cut), true, true), Some(true));
            assert!(w.older(obsolete_frontier, 4).is_none());
            assert_eq!(w.revision(), Some(3));
        }
        let current_frontier = view.at(cut).unwrap();
        let overlap = actor.older(current_frontier, 4).unwrap();
        assert!(view.observe(overlap));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(first, Some((1, 0)), false, true), None);
            assert_eq!(w.finish(refresh, None, false, true), None);
            assert!(w.pending(overlap));
            // An alleged terminal at the same ordinal cannot exhaust the history.
            assert_eq!(w.finish(overlap, Some(cut), false, true), Some(false));
            assert_eq!(w.view(), (Some(cut), true, Some(4)));
            assert_eq!(w.at(cut), Some(current_frontier));
        }
        let empty = actor.older(current_frontier, 5).unwrap();
        assert!(view.observe(empty));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(empty, None, true, true), Some(false));
            assert_eq!(w.view(), (Some(cut), true, Some(5)));
        }
        let advancing = actor.older(current_frontier, 6).unwrap();
        assert!(view.observe(advancing));
        let older_cut = (50, 0);
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(empty, None, false, true), None);
            assert_eq!(w.finish(advancing, Some(older_cut), true, true), Some(true));
            assert_eq!(w.finish(advancing, Some((49, 9)), false, true), None);
            assert_eq!(w.view(), (Some(older_cut), true, None));
            assert_eq!(w.revision(), Some(6));
            assert!(w.older(current_frontier, 7).is_none());
        }
        let last_frontier = view.at(older_cut).unwrap();
        let end = actor.older(last_frontier, 7).unwrap();
        assert!(view.observe(end));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(end, None, false, true), Some(true));
            assert_eq!(w.view(), (Some(older_cut), false, None));
            assert!(w.at(older_cut).is_none());
            assert!(w.older(last_frontier, 8).is_none());
        }
    }

}

// M53A: a latest refresh can shift the cut within the same second.
// Exercise the actual dual-reader transition with a one-row advancing page,
// then a server reply containing only the inclusive boundary.
#[cfg(test)]
mod m53a_shifted_same_second_cut {
    use super::*;

    #[test]
    fn moving_recent_cut_retires_inflight_older_and_singletons_advance_exactly_once() {
        let (mut actor, mut view) = (Window::default(), Window::default());
        let first = actor.recent(10, 4, 20, 1).unwrap();
        assert!(view.observe(first));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(first, Some((80, 4)), true, true), Some(true));
        }
        let former = view.at((80, 4)).unwrap();
        let old = actor.older(former, 2).unwrap();
        assert!(view.observe(old));
        let refresh = actor.recent(10, 4, 20, 3).unwrap();
        assert!(view.observe(refresh));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(refresh, Some((80, 7)), true, true), Some(true));
            assert_eq!(w.view(), (Some((80, 7)), true, None));
            assert!(w.older(former, 4).is_none());
        }
        let current = view.at((80, 7)).unwrap();
        let singleton = actor.older(current, 4).unwrap();
        assert!(view.observe(singleton));
        for w in [&mut actor, &mut view] {
            // A previous visit arrives after the newly admitted older page.
            assert_eq!(w.finish(old, Some((80, 1)), false, true), None);
            assert!(w.pending(singleton));
            assert_eq!(w.finish(singleton, Some((80, 6)), true, true), Some(true));
            assert_eq!(w.view(), (Some((80, 6)), true, None));
            assert!(w.older(current, 5).is_none());
        }
        let next = actor.older(view.at((80, 6)).unwrap(), 5).unwrap();
        assert!(view.observe(next));
        for w in [&mut actor, &mut view] {
            // The decoder strips a repeated inclusive boundary. A nonterminal
            // empty page is a failed attempt, not a successful new cursor.
            assert_eq!(w.finish(next, None, true, true), Some(false));
            assert_eq!(w.view(), (Some((80, 6)), true, Some(5)));
            assert_eq!(w.revision(), Some(4));
            assert_eq!(w.finish(next, None, false, true), None);
        }
        let retry = actor.older(view.at((80, 6)).unwrap(), 6).unwrap();
        assert!(view.observe(retry));
        for w in [&mut actor, &mut view] {
            // A single genuinely older row in the same second is not empty.
            assert_eq!(w.finish(retry, Some((80, 5)), true, true), Some(true));
            assert_eq!(w.view(), (Some((80, 5)), true, None));
        }
        let front = view.at((80, 5)).unwrap();
        let end = actor.older(front, 7).unwrap();
        assert!(view.observe(end));
        for w in [&mut actor, &mut view] {
            assert_eq!(w.finish(end, None, false, true), Some(true));
            assert_eq!(w.view(), (Some((80, 5)), false, None));
            assert!(w.older(front, 8).is_none());
        }
    }
}

#[cfg(test)]
mod m57h_cancelled_restore_paging {
    use super::*;

    #[test]
    fn cancelled_restore_keeps_the_exact_cut_across_same_second_and_previous_second_retries() {
        let (mut actor, mut view) = (Window::default(), Window::default());
        let recent = actor.recent(10, 4, 20, 40).unwrap();
        assert!(view.observe(recent));
        for reader in [&mut actor, &mut view] {
            assert_eq!(reader.finish(recent, Some((80, 2)), true, true), Some(true));
        }

        let start = view.at((80, 2)).unwrap();
        let restore = actor.older(start, 41).unwrap();
        assert!(view.observe(restore));
        for reader in [&mut actor, &mut view] {
            // A cancelled fetch is the host's failed-read boundary, not an
            // accepted empty page or a new cursor. Expose only the original cut.
            assert_eq!(reader.finish(restore, None, false, false), Some(false));
            assert_eq!(reader.view(), (Some((80, 2)), true, Some(41)));
            assert_eq!(reader.revision(), Some(40));
            assert_eq!(reader.at((80, 2)), Some(start));
            assert_eq!(reader.at((80, 1)), None);
        }

        let retry = actor.older(view.at((80, 2)).unwrap(), 42).unwrap();
        assert!(view.observe(retry));
        for reader in [&mut actor, &mut view] {
            // Delayed result from the cancelled request must not end an
            // active retry, even if its page would itself look well-formed.
            assert_eq!(reader.finish(restore, Some((79, 9)), false, true), None);
            assert!(reader.pending(retry));
            assert_eq!(reader.finish(retry, Some((80, 0)), true, true), Some(true));
            assert_eq!(reader.view(), (Some((80, 0)), true, None));
            assert_eq!(reader.revision(), Some(42));
            assert_eq!(reader.older(start, 43), None);
        }

        let zero = view.at((80, 0)).unwrap();
        let previous = actor.older(zero, 43).unwrap();
        assert!(view.observe(previous));
        for reader in [&mut actor, &mut view] {
            // Across seconds time dominates the ordinal, even at extremes.
            assert_eq!(
                reader.finish(previous, Some((79, u32::MAX)), true, true),
                Some(true)
            );
            assert_eq!(reader.view(), (Some((79, u32::MAX)), true, None));
            assert_eq!(reader.revision(), Some(43));
            assert_eq!(reader.at((80, 0)), None);
        }
    }
}
