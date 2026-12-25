use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

pub(super) type Hook = fn(&egui::Context, RawDisplayHandle, RawWindowHandle, u64, Option<bool>);

pub(super) struct Registry {
    pub(super) hook: OnceLock<Hook>,
    last_seq: AtomicU64,
}

impl Registry {
    pub(super) const fn new() -> Self {
        Self {
            hook: OnceLock::new(),
            last_seq: AtomicU64::new(0),
        }
    }

    pub(super) fn hook_for(&self, viewport: egui::ViewportId) -> Option<Hook> {
        if viewport == egui::ViewportId::ROOT {
            self.hook.get().copied()
        } else {
            None
        }
    }

    pub(super) fn next_seq(&self) -> Option<u64> {
        // Never recycle an ID, even on overflow.
        let mut last = self.last_seq.load(Ordering::Relaxed);
        while let Some(next) = last.checked_add(1) {
            match self.last_seq.compare_exchange_weak(
                last,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(next),
                Err(current) => last = current,
            }
        }
        None
    }
}

pub(super) fn observe_swap<E>(
    mut notify: impl FnMut(Option<bool>),
    swap: impl FnOnce() -> Option<Result<(), E>>,
) -> Option<Result<(), E>> {
    notify(None);
    // If a misbehaving observer removed the target, no swap happened. Do not invent a result.
    let result = swap()?;
    notify(Some(result.is_ok()));
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop(_: &egui::Context, _: RawDisplayHandle, _: RawWindowHandle, _: u64, _: Option<bool>) {}

    #[test]
    fn only_the_root_can_observe_and_registration_is_not_replaceable() {
        let registry = Registry::new();
        let child = egui::ViewportId::from_hash_of("secondary");
        assert!(registry.hook_for(egui::ViewportId::ROOT).is_none());
        assert!(registry.hook.set(noop).is_ok());
        assert!(registry.hook.set(noop).is_err());
        assert!(registry.hook_for(child).is_none());
        assert!(registry.hook_for(egui::ViewportId::ROOT).is_some());
        assert_eq!(registry.last_seq.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn observations_bracket_the_supplied_swap_and_preserve_its_error() {
        use std::cell::RefCell;

        for outcome in [Ok(()), Err("swap failed")] {
            let events = RefCell::new(Vec::new());
            let result = observe_swap(
                |phase| events.borrow_mut().push(match phase {
                    None => "before",
                    Some(true) => "ok",
                    Some(false) => "failed",
                }),
                || {
                    events.borrow_mut().push("swap");
                    Some(outcome)
                },
            );
            assert_eq!(result, Some(outcome));
            let expected = if outcome.is_ok() { "ok" } else { "failed" };
            assert_eq!(events.into_inner(), ["before", "swap", expected]);
        }
        let mut phases = Vec::new();
        let result = observe_swap::<()>(|phase| phases.push(phase), || None);
        assert!(result.is_none());
        assert_eq!(phases, [None]);
    }

    #[test]
    fn sequences_are_increasing_and_exhaustion_never_reuses_an_id() {
        let registry = Registry::new();
        assert_eq!(registry.next_seq(), Some(1));
        assert_eq!(registry.next_seq(), Some(2));
        registry.last_seq.store(u64::MAX - 1, Ordering::Relaxed);
        assert_eq!(registry.next_seq(), Some(u64::MAX));
        assert_eq!(registry.next_seq(), None);
        assert_eq!(registry.next_seq(), None);
    }
}
