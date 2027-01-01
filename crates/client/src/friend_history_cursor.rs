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
}
