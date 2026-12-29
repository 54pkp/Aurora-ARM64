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
    feedback_lease: Option<std::sync::Arc<()>>,
}

impl LinkRecovery {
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
        self.feedback_lease = None;
        std::mem::take(&mut self.rumbling)
    }

    pub(crate) fn disabled(&mut self) -> bool {
        self.healthy();
        self.stop_rumble()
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
