//! Observe native root-buffer submissions without observing other viewports.

use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

use raw_window_handle::{
    DisplayHandle, HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle,
    WindowHandle,
};

type Hook = fn(&egui::Context, RawDisplayHandle, RawWindowHandle, u64, Option<bool>);

struct Registry {
    hook: OnceLock<Hook>,
    last_seq: AtomicU64,
}

impl Registry {
    const fn new() -> Self {
        Self {
            hook: OnceLock::new(),
            last_seq: AtomicU64::new(0),
        }
    }

    fn hook_for(&self, viewport: egui::ViewportId) -> Option<Hook> {
        if viewport == egui::ViewportId::ROOT {
            self.hook.get().copied()
        } else {
            None
        }
    }

    fn next_seq(&self) -> Option<u64> {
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

static REGISTRY: Registry = Registry::new();

/// Register a process-wide observer of buffer swaps on the native glow root window.
/// The first registration returns `true`; later calls leave it in place and return `false`.
///
/// The callback receives the live context, borrowed native handles, and one monotonically
/// increasing sequence per observed swap. `None` precedes the swap; `Some(ok)` reports its
/// local return value, not whether or when a compositor displayed anything. The sequence
/// is independent of the egui pass counter. After egui finishes the root pass, the last in-paint
/// pass index is `ctx.cumulative_pass_nr_for(egui::ViewportId::ROOT).checked_sub(1)`.
/// Missing native handles or counter values are not synthesized.
///
/// Called synchronously on the rendering thread, with no renderer borrow or registry lock
/// held. Observe only: do not re-enter rendering, pump events, or retain the native handles.
pub fn set_root_present_hook(
    hook: fn(&egui::Context, RawDisplayHandle, RawWindowHandle, u64, Option<bool>),
) -> bool {
    REGISTRY.hook.set(hook).is_ok()
}

pub(crate) struct Submission<'w> {
    hook: Hook,
    display: DisplayHandle<'w>,
    window: WindowHandle<'w>,
    seq: u64,
}

impl<'w> Submission<'w> {
    pub(crate) fn prepare(
        viewport: egui::ViewportId,
        window: &'w winit::window::Window,
    ) -> Option<Self> {
        let hook = REGISTRY.hook_for(viewport)?;
        let display = window.display_handle().ok()?;
        let window = window.window_handle().ok()?;
        Some(Self {
            hook,
            display,
            window,
            seq: REGISTRY.next_seq()?,
        })
    }

    pub(crate) fn observe<E>(
        self,
        ctx: &egui::Context,
        swap: impl FnOnce() -> Option<Result<(), E>>,
    ) -> Option<Result<(), E>> {
        let display = self.display.as_raw();
        let window = self.window.as_raw();
        observe_swap(
            |phase| (self.hook)(ctx, display, window, self.seq, phase),
            swap,
        )
    }
}

fn observe_swap<E>(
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
