//! A host-side virtual Xbox 360 pad. Both sticks use the XInput convention (+Y up).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VirtualPadState {
    pub buttons: u16,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u8,
    pub rt: u8,
}

/// A route's retry clock and forwarded motor state belong to the physical
/// connection, not its model or current list position. A successful complete
/// backend observation is the only thing that clears accumulated failures.
#[derive(Default)]
pub(crate) struct LinkRecovery {
    retry_at: Option<std::time::Instant>,
    failures: u8,
    rumbling: bool,
    game_seq: u64,
    scope: Option<(model::AppId, Option<(u64,u64)>)>,
    game: Option<GameFeedback>,
    last_epoch: Option<(u64,u64,u64)>,
    withdraw_playbacks: bool,
    game_allowed: Option<bool>,
    owner_signal: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    feedback_lease: Option<std::sync::Arc<()>>,
}

#[derive(Clone, Copy)]
struct GameFeedback {
    ticket: u64,
    epoch: (u64,u64,u64),
    raw: (u16,u16),
    scaled: (u16,u16),
}

impl LinkRecovery {
    pub(crate) fn game_scope(&mut self, game: model::AppId, layout: Option<(u64,u64)>) {
        let next = Some((game,layout));
        if self.scope.is_some() && self.scope != next { self.stop_rumble(); }
        self.scope = next;
    }

    pub(crate) fn game_evidence(&self, ticket: u64) -> Option<((u64,u64,u64),(u16,u16))> {
        self.game.filter(|g| g.ticket==ticket).map(|g| (g.epoch,g.raw))
    }

    pub(crate) fn owner_signal(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> { self.owner_signal.clone() }

    pub(crate) fn prepare_game_poll(&mut self, epoch:(u64,u64,u64), allowed:bool) -> bool {
        if !allowed || self.game_allowed == Some(false) || self.last_epoch.is_some_and(|old|old != epoch)
            || self.owner_signal.as_ref().is_some_and(|s| !s.load(std::sync::atomic::Ordering::Acquire)) {
            self.stop_rumble();
        }
        self.last_epoch = Some(epoch);
        self.game_allowed = Some(allowed);
        std::mem::take(&mut self.withdraw_playbacks)
    }

    pub(crate) fn game_motors(&self, ticket: u64) -> Option<(u16,u16)> {
        self.game.filter(|g| g.ticket == ticket).map(|g| g.scaled)
    }

    // Only actual source evidence may create an intent. A clock refresh may
    // maintain that intent, never create one after a permission/route boundary.
    pub(crate) fn observe_game(&mut self, sample: Option<((u16,u16),bool)>, epoch: (u64,u64,u64),
        scale: impl Fn((u16,u16)) -> (u16,u16)) -> Option<(u64,(u16,u16),bool)> {
        if self.game.is_some_and(|g| g.epoch != epoch || scale(g.raw) == (0,0)) { self.stop_rumble(); }
        if let Some(g) = &mut self.game { g.scaled = scale(g.raw); }
        let (raw, edge) = sample?;
        let motors = scale(raw);
        if motors == (0,0) { self.clear_intent(); return None; }
        if !edge { return self.game.filter(|g| g.raw == raw).map(|g| (g.ticket,g.scaled,false)); }
        self.clear_intent(); // fences delayed fallback work carrying a different edge
        self.game_seq = self.game_seq.checked_add(1)?;
        self.game = Some(GameFeedback { ticket:self.game_seq, epoch, raw, scaled:motors });
        self.owner_signal = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)));
        self.rumble(motors.0,motors.1);
        Some((self.game_seq,motors,true))
    }

    pub(crate) fn may_create(&self, now: std::time::Instant) -> bool {
        self.retry_at.is_none_or(|deadline| now >= deadline)
    }

    pub(crate) fn healthy(&mut self) {
        self.retry_at = None;
        self.failures = 0;
    }

    pub(crate) fn failed(&mut self, now: std::time::Instant) -> bool {
        let delay = std::time::Duration::from_millis(250u64 << self.failures.min(4));
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + delay);
        self.stop_rumble()
    }

    pub(crate) fn rumble(&mut self, low: u16, high: u16) {
        self.rumbling = low != 0 || high != 0;
        if self.rumbling {
            self.feedback_lease.get_or_insert_with(|| std::sync::Arc::new(()));
        } else {
            self.feedback_lease = None;
        }
    }

    pub(crate) fn feedback_lease(&self) -> Option<std::sync::Weak<()>> {
        self.feedback_lease.as_ref().map(std::sync::Arc::downgrade)
    }

    pub(crate) fn stop_rumble(&mut self) -> bool {
        self.withdraw_playbacks = true;
        self.clear_intent()
    }

    fn revoke_game_signal(&mut self) {
        // Delayed admissions and the accepted motor both hold clones. Taking
        // our Arc alone does not retire the capability they already hold.
        if let Some(signal) = self.owner_signal.take() {
            signal.store(false, std::sync::atomic::Ordering::Release);
        }
    }

    fn clear_intent(&mut self) -> bool {
        self.revoke_game_signal();
        self.feedback_lease = None;
        self.game = None;
        std::mem::take(&mut self.rumbling)
    }

    pub(crate) fn disabled(&mut self) -> bool {
        self.healthy();
        self.stop_rumble()
    }
}

impl Drop for LinkRecovery {
    fn drop(&mut self) {
        self.revoke_game_signal();
    }
}

/// Reserve in the user's existing physical order, independently of backend
/// success. A failed earlier connection cannot lend its intended slot to a
/// later device and evict the latter when it recovers. Publish only a healthy
/// route, never this reservation alone.
pub(crate) fn reserve_slot(eligible: bool, next: &mut usize) -> Option<usize> {
    if !eligible || *next >= 4 { return None; }
    let slot = *next;
    *next += 1;
    Some(slot)
}

#[cfg(test)]
mod link_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn w52_vpad_backoff_recovery_and_motor_retirement_are_connection_local() {
        let mut a = LinkRecovery::default();
        let mut b = LinkRecovery::default();
        let mut now = Instant::now();
        assert!(a.may_create(now) && b.may_create(now));
        a.rumble(50, 0);
        b.rumble(0, 80);
        let stale_a = a.feedback_lease().unwrap();
        let live_b = b.feedback_lease().unwrap();
        for (i, millis) in [250, 500, 1000, 2000, 4000, 4000].into_iter().enumerate() {
            assert!(a.may_create(now));
            assert_eq!(a.failed(now), i == 0);
            assert_eq!(stale_a.strong_count(), 0);
            assert_ne!(live_b.strong_count(), 0);
            assert!(!a.may_create(now + Duration::from_millis(millis - 1)));
            assert!(b.may_create(now));
            now += Duration::from_millis(millis);
            assert!(a.may_create(now));
        }
        a.healthy();
        assert!(!a.failed(now));
        assert!(a.may_create(now + Duration::from_millis(250)));
        a.healthy(); // successful current backend observation, not just elapsed time
        assert!(b.disabled(), "another pad retains its own motor state");
        assert_eq!(live_b.strong_count(), 0);
        assert!(!b.disabled());
        a.rumble(80, 10);
        let fresh_a = a.feedback_lease().unwrap();
        assert_ne!(fresh_a.strong_count(), 0);
        assert_eq!(stale_a.strong_count(), 0);
        a.rumble(0, 0);
        assert_eq!(fresh_a.strong_count(), 0);
        assert!(!a.disabled());
        assert!(a.may_create(now));
        // Removal drops this connection's clock; a new connection does not
        // inherit an earlier same-model failure or pending motor request.
        let replacement = LinkRecovery::default();
        assert!(replacement.may_create(now));
    }

    #[test]
    fn w52_vpad_failed_reservation_does_not_reassign_another_controller() {
        let publish = |eligible: [bool; 5], healthy: [bool; 5]| {
            let mut next = 0;
            std::array::from_fn::<_, 5, _>(|i| reserve_slot(eligible[i], &mut next).filter(|_| healthy[i]))
        };
        assert_eq!(publish([true; 5], [false, true, true, true, true]), [None, Some(1), Some(2), Some(3), None]);
        assert_eq!(publish([true; 5], [true; 5]), [Some(0), Some(1), Some(2), Some(3), None]);
        assert_eq!(publish([false, true, true, true, true], [true; 5]), [None, Some(0), Some(1), Some(2), Some(3)]);
    }
    #[test]
    fn w53_game_feedback_origin_retires_held_ticket_on_switch_and_fresh_edge() {
        use std::sync::atomic::Ordering::Acquire;
        let epoch = (2, 9, 1);
        let raw = (700, 300);
        let mut link = LinkRecovery::default();
        link.game_scope(42, Some((7, 1)));
        assert!(!link.prepare_game_poll(epoch, true));
        let (ticket, _, true) = link.observe_game(Some((raw, true)), epoch, |v| v).unwrap() else {
            panic!("the initial edge must be fresh")
        };
        let old = link.owner_signal().unwrap();
        let old_lease = link.feedback_lease().unwrap();
        link.game_scope(42, Some((7, 1)));
        assert_eq!(link.observe_game(Some((raw, false)), epoch, |v| v), Some((ticket, raw, false)));
        assert!(old.load(Acquire), "same session continues the original ticket");

        link.game_scope(51, Some((8, 1)));
        assert!(link.prepare_game_poll(epoch, true), "withdraw pending old plays at switch");
        assert!(!link.prepare_game_poll(epoch, true), "withdrawal is one-shot");
        assert_eq!(link.game_evidence(ticket), None);
        assert_eq!(old_lease.strong_count(), 0);
        assert!(!old.load(Acquire), "a retained late source capability must be revoked");
        assert_eq!(link.observe_game(Some((raw, false)), epoch, |v| v), None);

        link.game_scope(42, Some((9, 1)));
        assert!(link.prepare_game_poll(epoch, true));
        let (new, motors, fresh) = link.observe_game(Some((raw, true)), epoch, |v| v).unwrap();
        assert_eq!((motors, fresh), (raw, true));
        assert_ne!(new, ticket);
        let current = link.owner_signal().unwrap();
        let (new_edge, _, _) = link.observe_game(Some((raw, true)), epoch, |v| v).unwrap();
        assert_ne!(new_edge, new);
        assert_eq!(link.game_motors(new), None);
        assert!(!current.load(Acquire));
        let latest = link.owner_signal().unwrap();
        // A later driver callback on the old signal cannot revoke the new play.
        old.store(false, std::sync::atomic::Ordering::Release);
        assert!(latest.load(Acquire));
        assert!(!link.prepare_game_poll(epoch, true));
        assert_eq!(link.game_motors(new_edge), Some(raw));
    }

    #[test]
    fn w53_game_feedback_zero_failure_and_disconnect_revoke_only_original_origin() {
        use std::sync::atomic::Ordering::Acquire;
        let epoch = (4, 0, 3);
        let raw = (900, 450);
        let start = || {
            let mut link = LinkRecovery::default();
            link.game_scope(42, Some((19, 2)));
            assert!(!link.prepare_game_poll(epoch, true));
            let (ticket, _, _) = link.observe_game(Some((raw, true)), epoch, |v| v).unwrap();
            let signal = link.owner_signal().unwrap();
            let lease = link.feedback_lease().unwrap();
            (link, ticket, signal, lease)
        };
        let (replacement, replacement_ticket, replacement_signal, replacement_lease) = start();
        let (mut zero, zero_ticket, zero_signal, zero_lease) = start();
        assert!(zero.observe_game(Some(((0, 0), true)), epoch, |v| v).is_none());
        assert_eq!(zero.game_motors(zero_ticket), None);
        assert_eq!(zero_lease.strong_count(), 0);
        assert!(!zero_signal.load(Acquire));
        assert!(!zero.prepare_game_poll(epoch, true), "normal zero is not a route reset");

        let (mut failed, _, failed_signal, failed_lease) = start();
        assert!(failed.failed(Instant::now()));
        assert!(failed.prepare_game_poll(epoch, true));
        assert_eq!(failed_lease.strong_count(), 0);
        assert!(!failed_signal.load(Acquire));

        assert!(replacement_signal.load(Acquire));
        assert_eq!(replacement_lease.strong_count(), 1);
        assert_eq!(replacement.game_motors(replacement_ticket), Some(raw));
    }

    #[test]
    fn w53_game_feedback_disconnect_does_not_leave_an_owned_admission() {
        use std::sync::atomic::Ordering::Acquire;
        let epoch = (1, 2, 3);
        let raw = (850, 230);
        let start = || {
            let mut link = LinkRecovery::default();
            link.game_scope(42, Some((4, 1)));
            assert!(!link.prepare_game_poll(epoch, true));
            let (ticket, _, _) = link.observe_game(Some((raw, true)), epoch, |v| v).unwrap();
            let signal = link.owner_signal().unwrap();
            let lease = link.feedback_lease().unwrap();
            (link, ticket, signal, lease)
        };
        let (replacement, replacement_ticket, replacement_signal, replacement_lease) = start();
        let (disconnected, _, departed_signal, departed_lease) = start();
        drop(disconnected);
        assert_eq!(departed_lease.strong_count(), 0);
        assert!(!departed_signal.load(Acquire), "same-model replacement cannot inherit the disconnected origin");
        assert!(replacement_signal.load(Acquire));
        assert_eq!(replacement_lease.strong_count(), 1);
        assert_eq!(replacement.game_motors(replacement_ticket), Some(raw));
    }

}

/// Mouse reports never ride the Xbox/SHM event channel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RelativeMotion {
    pub dx: i32,
    pub dy: i32,
}

impl RelativeMotion {
    pub fn is_empty(self) -> bool {
        self.dx == 0 && self.dy == 0
    }

    pub fn accumulate(&mut self, next: Self) {
        self.dx = self.dx.saturating_add(next.dx);
        self.dy = self.dy.saturating_add(next.dy);
    }
}

#[cfg(target_os = "linux")]
#[path = "vpad_linux.rs"]
mod linux;
#[cfg(any(windows, test))]
#[path = "vpad_windows.rs"]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{VirtualXboxPad, is_available};
#[cfg(all(test,target_os="linux"))]
pub(crate) use linux::recorded_feedback;
#[cfg(target_os = "linux")]
pub(crate) use linux::RelativePointer;
#[cfg(windows)]
pub use windows::{VirtualXboxPad, is_available};

pub fn backend_name() -> &'static str {
    if cfg!(windows) {
        "ViGEmBus"
    } else if cfg!(target_os = "linux") {
        "uinput"
    } else {
        "unsupported"
    }
}

pub fn unavailable_hint() -> &'static str {
    if cfg!(windows) {
        "Install the ViGEmBus driver."
    } else if cfg!(target_os = "linux") {
        "Load the uinput module and grant your user read/write access to /dev/uinput."
    } else {
        "Use Linux or Windows for virtual controller output."
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod unsupported {
    use super::*;
    pub fn is_available() -> bool {
        false
    }
    pub struct VirtualXboxPad(());
    impl VirtualXboxPad {
        pub fn create(_: &str) -> Result<Self, String> {
            Err(unavailable_hint().into())
        }
        pub fn update(&mut self, _: VirtualPadState) -> Result<(), String> {
            Err(unavailable_hint().into())
        }
        pub fn poll_rumble(&mut self) -> Option<(u16, u16)> {
            None
        }
    }
}
#[cfg(not(any(windows, target_os = "linux")))]
pub use unsupported::{VirtualXboxPad, is_available};
