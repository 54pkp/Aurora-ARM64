//! Observe native root-buffer submissions without observing other viewports.

#[path = "root_present_core.rs"]
mod observer;
use observer::{Hook, Registry, observe_swap};
use raw_window_handle::{
    DisplayHandle, HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle,
    WindowHandle,
};

static REGISTRY: Registry = Registry::new();

/// Register a process-wide observer of buffer swaps on the native glow root window.
/// The first registration returns `true`; later calls leave it in place and return `false`.
///
/// The callback receives the live context, borrowed native handles, and one monotonically
/// increasing sequence per observed swap. `None` precedes the swap; `Some(ok)` reports its
/// local return value, not whether or when a compositor displayed anything. The sequence
/// is independent of the egui pass counter. The consumer must observe the actual retained
/// paint pass separately and check the completed counters before associating a swap.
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
