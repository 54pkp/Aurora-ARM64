//! Optional tap on the single host reader used by the launcher.
//! Only one inspection view owns the tap. While it is open, launcher
//! navigation is suspended but game bindings and virtual pads are untouched.
use super::{DetectionSnapshot, LauncherPadFrame, LauncherPadSample, platform, snapshot_lock};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};

/// Opaque grant for one observed controller and one live IMU source generation.
/// A recycled UI slot, a same-model pad and a reopened IMU cannot reuse it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GyroCalibrationScope {
    endpoint: Arc<str>,
    generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GyroSource {
    Sdl3,
    #[cfg(target_os = "linux")]
    OdinImu(u32),
}

use super::gyro::GyroBias;
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Default)]
struct GyroBiasBank {
    generation: u64,
    live: BTreeMap<Arc<str>, (u64, GyroBias)>,
}

impl GyroBiasBank {
    fn open(&mut self, endpoint: &str) -> Option<GyroCalibrationScope> {
        if endpoint.is_empty() {
            return None;
        }
        self.generation = self.generation.checked_add(1)?;
        let scope = GyroCalibrationScope {
            endpoint: Arc::from(endpoint),
            generation: self.generation,
        };
        self.live.insert(scope.endpoint.clone(), (scope.generation, GyroBias::default()));
        Some(scope)
    }

    fn snapshot(&self, endpoint: &str) -> Option<(GyroCalibrationScope, GyroBias)> {
        let (endpoint, &(generation, bias)) = self.live.get_key_value(endpoint)?;
        Some((GyroCalibrationScope { endpoint: endpoint.clone(), generation }, bias))
    }

    fn read(&self, scope: &GyroCalibrationScope) -> Option<GyroBias> {
        let &(generation, bias) = self.live.get(&scope.endpoint)?;
        (generation == scope.generation).then_some(bias)
    }

    fn apply(&mut self, scope: &GyroCalibrationScope, bias: GyroBias) -> bool {
        let Some((generation, stored)) = self.live.get_mut(&scope.endpoint) else {
            return false;
        };
        if *generation != scope.generation || !bias.calibrated
            || !bias.offset_deg_s.iter().all(|value| value.is_finite()) {
            return false;
        }
        *stored = bias.sanitized();
        true
    }

    fn clear_if_matches(&mut self, scope: &GyroCalibrationScope, expected: GyroBias) -> bool {
        let Some((generation, stored)) = self.live.get_mut(&scope.endpoint) else {
            return false;
        };
        // One bank lock compares the exact live source generation and the
        // painted completed offset, including signed-zero bits. A completed
        // zero bias is distinct from an uncalibrated reader.
        if *generation != scope.generation || !expected.calibrated || !stored.calibrated
            || !expected.offset_deg_s.iter().all(|value| value.is_finite())
            || stored.offset_deg_s.map(f32::to_bits) != expected.offset_deg_s.map(f32::to_bits) {
            return false;
        }
        *stored = GyroBias::default();
        true
    }

    fn close(&mut self, scope: &GyroCalibrationScope) {
        if self.read(scope).is_some() {
            self.live.remove(&scope.endpoint);
        }
    }
}

fn biases() -> std::sync::MutexGuard<'static, GyroBiasBank> {
    static BANK: OnceLock<Mutex<GyroBiasBank>> = OnceLock::new();
    BANK.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Only the existing runtime input handle can open/revoke a scope.
#[derive(Default)]
pub(super) struct GyroEndpoint(Option<(GyroCalibrationScope, GyroSource)>);

impl GyroEndpoint {
    pub(super) fn observe(&mut self, endpoint: Option<&str>, source: Option<GyroSource>) -> GyroBias {
        let Some((endpoint, source)) = endpoint.zip(source) else {
            self.revoke();
            return GyroBias::default();
        };
        let mut bank = biases();
        if let Some((scope, previous)) = &self.0
            && scope.endpoint.as_ref() == endpoint && *previous == source {
            return bank.read(scope).unwrap_or_default();
        }
        if let Some((old, _)) = self.0.take() {
            bank.close(&old);
        }
        self.0 = bank.open(endpoint).map(|scope| (scope, source));
        GyroBias::default()
    }

    pub(super) fn revoke(&mut self) {
        if let Some((old, _)) = self.0.take() {
            biases().close(&old);
        }
    }
}

impl Drop for GyroEndpoint {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl GyroCalibrationScope {
    /// Explicitly retire only the completed bias that was reviewed on this
    /// live connection. No legacy/global write, source restart or fake zero
    /// calibration; the caller must still verify the same scope's readback.
    pub fn clear_if_matches(&self, expected: GyroBias) -> bool {
        biases().clear_if_matches(self, expected)
    }
}

/// Current scoped calibration; no fallback to an unbound/global legacy value.
pub fn gyro_calibration_snapshot(endpoint: &str) -> Option<(GyroCalibrationScope, GyroBias)> {
    biases().snapshot(endpoint)
}

/// Apply a completed sample to the same currently live device and source.
/// This is a session write only; it never mutates the legacy bias file.
pub fn apply_gyro_calibration(scope: &GyroCalibrationScope, bias: GyroBias) -> bool {
    biases().apply(scope, bias)
}

#[cfg(test)]
mod scoped_gyro_tests {
    use super::*;

    #[test]
    fn w52_gyro_clear_is_atomic_on_live_generation_and_exact_completed_value() {
        let mut bank = GyroBiasBank::default();
        let a = bank.open("synthetic-a").unwrap();
        let b = bank.open("synthetic-b").unwrap();
        let zero = GyroBias { calibrated: true, offset_deg_s: [0.0; 3] };
        let nonzero = GyroBias { calibrated: true, offset_deg_s: [0.2, -0.1, 0.3] };
        assert!(!bank.clear_if_matches(&a, GyroBias::default()));
        assert!(bank.apply(&a, zero));
        assert!(bank.apply(&b, nonzero));
        assert!(!bank.clear_if_matches(&a, GyroBias { offset_deg_s: [0.0, -0.0, 0.0], ..zero }));
        assert!(bank.read(&a).unwrap().calibrated, "calibrated zero is not a cleared bias");
        assert!(bank.clear_if_matches(&a, zero));
        assert_eq!(bank.snapshot("synthetic-a"), Some((a.clone(), GyroBias::default())));
        assert_eq!(bank.read(&b), Some(nonzero));
        assert!(!bank.clear_if_matches(&a, zero));
        assert!(bank.apply(&a, zero));
        // Competing apply on this generation changes the exact prior value.
        assert!(bank.apply(&a, nonzero));
        assert!(!bank.clear_if_matches(&a, zero));
        assert_eq!(bank.read(&a), Some(nonzero));
        let successor = bank.open("synthetic-a").unwrap();
        assert!(bank.apply(&successor, nonzero));
        assert!(!bank.clear_if_matches(&a, nonzero), "same endpoint, new generation");
        assert_eq!(bank.read(&successor), Some(nonzero));
        assert_eq!(bank.read(&b), Some(nonzero));
        bank.close(&successor);
        assert!(!bank.clear_if_matches(&successor, nonzero));
    }

    #[test]
    fn w09_k6_gyro_calibration_never_crosses_pad_or_source_generation() {
        let mut bank = GyroBiasBank::default();
        let a = bank.open("pad-a").unwrap();
        let b = bank.open("pad-b").unwrap();
        let bias = GyroBias { calibrated: true, offset_deg_s: [0.1, -0.2, 0.3] };
        assert!(bank.apply(&a, bias));
        assert_eq!(bank.read(&a), Some(bias));
        assert_eq!(bank.read(&b), Some(GyroBias::default()));
        assert_eq!(bank.snapshot("pad-a"), Some((a.clone(), bias)));

        let after_source_change = bank.open("pad-a").unwrap();
        assert_ne!(a, after_source_change);
        bank.close(&a); // A late destructor cannot revoke the new owner.
        assert!(!bank.apply(&a, bias));
        assert_eq!(bank.read(&after_source_change), Some(GyroBias::default()));
        bank.close(&after_source_change);
        assert!(bank.snapshot("pad-a").is_none());
        assert!(!bank.apply(&after_source_change, bias));

        let after_reconnect = bank.open("pad-a-new-connection").unwrap();
        assert_eq!(bank.read(&after_reconnect), Some(GyroBias::default()));
        assert!(!bank.apply(&b, GyroBias { calibrated: true, offset_deg_s: [f32::NAN, 0., 0.] }));
        assert_eq!(bank.read(&b), Some(GyroBias::default()));
    }

    #[test]
    fn w53_m29e_gyro_endpoint_same_slot_swap_and_reconnect_revoke_prior_bias() {
        let ep_a = "w53-m29e-slot0-dev-a";
        let ep_b = "w53-m29e-slot0-dev-b";
        let bias_a = GyroBias { calibrated: true, offset_deg_s: [0.15, -0.25, 0.05] };
        let bias_b = GyroBias { calibrated: true, offset_deg_s: [-0.1, 0.2, -0.3] };

        let mut endpoint = GyroEndpoint::default();
        assert_eq!(endpoint.observe(Some(ep_a), Some(GyroSource::Sdl3)), GyroBias::default());
        let (scope_a, _) = gyro_calibration_snapshot(ep_a).unwrap();
        assert!(apply_gyro_calibration(&scope_a, bias_a));
        assert_eq!(endpoint.observe(Some(ep_a), Some(GyroSource::Sdl3)), bias_a);

        // Same-slot hot-swap to a different device immediately revokes device A's scope and bias.
        assert_eq!(endpoint.observe(Some(ep_b), Some(GyroSource::Sdl3)), GyroBias::default());
        assert!(gyro_calibration_snapshot(ep_a).is_none());
        assert!(!apply_gyro_calibration(&scope_a, bias_a));
        assert!(!scope_a.clear_if_matches(bias_a));

        let (scope_b1, _) = gyro_calibration_snapshot(ep_b).unwrap();
        assert!(apply_gyro_calibration(&scope_b1, bias_b));
        assert_eq!(endpoint.observe(Some(ep_b), Some(GyroSource::Sdl3)), bias_b);

        // Disconnect and reconnect on the same endpoint opens a new generation with clean bias.
        assert_eq!(endpoint.observe(None, None), GyroBias::default());
        assert!(gyro_calibration_snapshot(ep_b).is_none());
        assert_eq!(endpoint.observe(Some(ep_b), Some(GyroSource::Sdl3)), GyroBias::default());
        let (scope_b2, _) = gyro_calibration_snapshot(ep_b).unwrap();
        assert_ne!(scope_b1, scope_b2);
        assert!(!apply_gyro_calibration(&scope_b1, bias_b));
        assert!(!scope_b1.clear_if_matches(bias_b));

        drop(endpoint);
        assert!(gyro_calibration_snapshot(ep_b).is_none());
    }
}

type Listener = dyn Fn(&DetectionSnapshot) + Send + Sync;
struct Tap {
    enabled: AtomicBool,
    listener: Mutex<Option<Weak<Listener>>>,
}
static TAP: Tap = Tap::new();

impl Tap {
    const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            listener: Mutex::new(None),
        }
    }
    fn attach(&self, callback: Arc<Listener>) -> Subscription<'_> {
        let mut slot = self.listener.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(Arc::downgrade(&callback));
        self.enabled.store(true, Ordering::Release);
        Subscription { tap: self, callback }
    }
    fn notify(&self, next: &DetectionSnapshot) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(cb) = listener {
            // Never call UI code under either service mutex.
            cb(next);
        }
    }
}

struct Subscription<'a> {
    tap: &'a Tap,
    callback: Arc<Listener>,
}
impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        let mut slot = self.tap.listener.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|current| current.ptr_eq(&Arc::downgrade(&self.callback)))
        {
            *slot = None;
            self.tap.enabled.store(false, Ordering::Release);
        }
    }
}

impl DetectionSnapshot {
    /// Subscribe to live input inspection until the returned handle is dropped.
    /// The callback runs on the host reader and must not wait for the UI.
    /// This temporarily suspends navigation for the launcher subscriber.
    /// A new inspection replaces an existing one. An in-flight callback can
    /// still finish after a handle is dropped.
    #[must_use]
    pub fn inspect_inputs(callback: impl Fn(&Self) + Send + Sync + 'static) -> impl Drop + Send + Sync {
        let guard = TAP.attach(Arc::new(callback));
        platform::ensure_ui_reader();
        guard
    }
}

pub(super) fn active() -> bool {
    TAP.enabled.load(Ordering::Acquire)
}

pub(super) fn publish(next: DetectionSnapshot) {
    if TAP.enabled.load(Ordering::Acquire) {
        let snapshot = next.clone();
        *snapshot_lock().lock().unwrap_or_else(|e| e.into_inner()) = next;
        TAP.notify(&snapshot);
    } else {
        *snapshot_lock().lock().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

fn sanitize_axis(v: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        let clamped = v.clamp(min, max);
        if clamped == 0.0 { 0.0 } else { clamped }
    } else {
        0.0
    }
}

fn sanitize_sample(sample: &mut LauncherPadSample) {
    sample.lx = sanitize_axis(sample.lx, -1.0, 1.0);
    sample.ly = sanitize_axis(sample.ly, -1.0, 1.0);
    sample.rx = sanitize_axis(sample.rx, -1.0, 1.0);
    sample.ry = sanitize_axis(sample.ry, -1.0, 1.0);
    sample.lt = sanitize_axis(sample.lt, 0.0, 1.0);
    sample.rt = sanitize_axis(sample.rt, 0.0, 1.0);
    for pad in &mut sample.touchpads {
        pad.x = sanitize_axis(pad.x, 0.0, 1.0);
        pad.y = sanitize_axis(pad.y, 0.0, 1.0);
    }
}

/// Owned only by the host reader, between the hardware sampler and the
/// launcher. We leave game bindings, virtual controllers and the live input
/// snapshot alone. During a test the launcher sees the real connection count
/// and no samples. Its ordinary disconnect path clears auto-repeat, Guide
/// chords, touch contacts and confirm-down, without a synthetic Guide release.
#[derive(Default)]
pub(super) struct LauncherOutput {
    pub(super) last: Option<LauncherPadFrame>,
    held: Vec<LauncherPadSample>,
}

impl LauncherOutput {
    pub(super) fn filter(&mut self, frame: &mut LauncherPadFrame, inspecting: bool) {
        // Deduplicate any transient duplicate pad IDs during hotplug/reconnect
        // (keeping the freshest sample) and sanitize non-finite axes so
        // frame equality and release thresholds never stall or emit duplicates.
        let original_len = frame.pads.len();
        let mut unique: Vec<LauncherPadSample> = Vec::with_capacity(original_len);
        for mut sample in frame.pads.drain(..) {
            sanitize_sample(&mut sample);
            if let Some(existing) = unique.iter_mut().find(|p| p.id == sample.id) {
                *existing = sample;
            } else {
                unique.push(sample);
            }
        }
        let duplicates = original_len - unique.len();
        frame.pads = unique;
        if duplicates > 0 {
            frame.connected = frame.connected.saturating_sub(duplicates);
        }
        if frame.connected == 0 {
            // Treat disconnect as authoritative even when a producer delivers its last
            // buffered sample alongside count=0. Never replay buttons/axes/touch on reuse.
            frame.pads.clear();
            self.held.clear();
            return;
        }
        if inspecting {
            self.held = std::mem::take(&mut frame.pads);
        } else {
            self.held.retain_mut(|old| {
                frame
                    .pads
                    .iter_mut()
                    .find(|p| p.id == old.id)
                    .is_some_and(|current| suppress_held(old, current))
            });
        }
    }
}

/// A controller may still be held when pressing Escape, switching windows,
/// unplugging another pad or touching Return. Suppress only controls that
/// have not yet returned to neutral, independently per device. A drifting
/// stick must not prevent exit or disable a different control.
fn suppress_held(old: &mut LauncherPadSample, current: &mut LauncherPadSample) -> bool {
    const GUIDE: u16 = 0x0400;
    const QUICK: u16 = 0x3000; // Physical A or swapped confirm.
    // Match the launcher's real Guide partners: A/B/X, LB (magnifier),
    // RB (screenshot), Back (save clip). Y/Start/D-pad are not partners.
    const PARTNERS: u16 = QUICK | 0x4000 | 0x0100 | 0x0200 | 0x0020;
    let down = current.buttons & PARTNERS;
    // A split report may add both Guide and a fresh partner while another
    // partner is still held from inspection. Any overlap on this device
    // joins the existing release guard; requiring every partner to be old
    // would leak Guide or a new shortcut from that very same report.
    let held_partner = down & old.buttons != 0;
    if current.buttons & GUIDE != 0 && (held_partner || old.misc) {
        old.buttons |= GUIDE;
    }
    if old.buttons & GUIDE != 0 {
        if (old.buttons | current.buttons) & QUICK != 0 {
            old.misc |= current.misc;
        }
        old.buttons |= down;
    }
    old.buttons &= current.buttons;
    current.buttons &= !old.buttons;
    old.misc &= current.misc;
    current.misc &= !old.misc;
    let mut pending = old.buttons != 0 || old.misc;
    // Smallest release thresholds in bigpicture/input.rs. Group the two
    // axes of each stick so pushing across a diagonal cannot leak a turn.
    for (ox, oy, x, y) in [
        (&mut old.lx, &mut old.ly, &mut current.lx, &mut current.ly),
        (&mut old.rx, &mut old.ry, &mut current.rx, &mut current.ry),
    ] {
        if ox.abs().max(oy.abs()) > 0.25 && x.abs().max(y.abs()) > 0.25 {
            (*x, *y) = (0.0, 0.0);
            pending = true;
        } else {
            (*ox, *oy) = (0.0, 0.0);
        }
    }
    for (before, now) in [(&mut old.lt, &mut current.lt), (&mut old.rt, &mut current.rt)] {
        if *before > 0.2 && *now > 0.2 {
            *now = 0.0;
            pending = true;
        } else {
            *before = 0.0;
        }
    }
    for (before, now) in old.touchpads.iter_mut().zip(&mut current.touchpads) {
        if (before.down || before.click) && (now.down || now.click) {
            *now = Default::default();
            pending = true;
        } else {
            *before = Default::default();
        }
    }
    pending
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn pad(id: u32, buttons: u16) -> LauncherPadSample {
        LauncherPadSample {
            id,
            buttons,
            ..Default::default()
        }
    }

    fn run(filter: &mut LauncherOutput, pads: &[LauncherPadSample], inspecting: bool) -> Vec<LauncherPadSample> {
        let mut frame = LauncherPadFrame {
            connected: pads.len(),
            pads: pads.to_vec(),
        };
        filter.filter(&mut frame, inspecting);
        assert_eq!(frame.connected, pads.len());
        frame.pads
    }

    #[test]
    fn inspection_clears_launcher_chords_and_masks_held_controls_until_released() {
        let mut out = LauncherOutput::default();
        let down = LauncherPadSample {
            buttons: 0x1000 | 0x0400 | 0x0001,
            misc: true,
            lx: 0.9,
            ly: 0.5,
            ry: -0.8,
            lt: 0.7,
            rt: 0.9,
            touchpads: [
                super::super::TouchpadFinger {
                    down: true,
                    click: true,
                    ..Default::default()
                },
                Default::default(),
            ],
            ..pad(1, 0)
        };
        // Unmodified before the test and invisible to the launcher while open.
        assert_eq!(run(&mut out, &[down], false), [down]);
        assert!(run(&mut out, &[down], true).is_empty());
        let still_held = LauncherPadSample {
            buttons: down.buttons | 0x4000,
            ..down
        };
        assert_eq!(run(&mut out, &[still_held], false), [pad(1, 0)]);
        // A Guide + X chord cannot become an X command after dropping Guide.
        assert_eq!(run(&mut out, &[pad(1, 0x4000)], false), [pad(1, 0)]);
        assert_eq!(run(&mut out, &[pad(1, 0)], false), [pad(1, 0)]);
        assert!(out.held.is_empty());
        assert_eq!(run(&mut out, &[down], false), [down]);
    }

    #[test]
    fn disconnect_discards_stale_final_packet_and_all_held_guards() {
        let mut out = LauncherOutput::default();
        let hot = LauncherPadSample { buttons: 0xffff, misc: true, lx: 1., ry: -1., lt: 1., rt: 1., ..pad(4, 0) };
        run(&mut out, &[hot], true);
        let mut lost = LauncherPadFrame { connected: 0, pads: vec![hot] };
        out.filter(&mut lost, false);
        assert!(lost.pads.is_empty() && out.held.is_empty());
        assert_eq!(run(&mut out, &[pad(4, 0)], false), [pad(4, 0)]);
    }

    #[test]
    fn split_shortcut_on_exit_does_not_become_a_menu_or_confirm() {
        for face in [0x1000, 0x2000, 0x4000] {
            let mut out = LauncherOutput::default();
            run(&mut out, &[pad(1, face)], true);
            for bits in [face, face | 0x0400, 0x0400, 0] {
                assert_eq!(run(&mut out, &[pad(1, bits), pad(2, 0x8000)], false), [pad(1, 0), pad(2, 0x8000)]);
            }
            assert_eq!(run(&mut out, &[pad(1, 0x0400)], false), [pad(1, 0x0400)]);
        }
    }

    #[test]
    fn w52_guide_exit_masks_each_native_partner_in_both_orders_and_releases() {
        const GUIDE: u16 = 0x0400;
        // Exact input.rs XInput bits for A/B/X, LB/RB/Back.
        for partner in [0x1000, 0x2000, 0x4000, 0x0100, 0x0200, 0x0020] {
            let chord = GUIDE | partner;
            for initial in [GUIDE, partner] {
                for trailing in [GUIDE, partner, 0] {
                    let mut out = LauncherOutput::default();
                    assert!(run(&mut out, &[pad(1, initial), pad(2, 0)], true).is_empty());
                    // Another controller is independent even when it
                    // presses that exact same chord during the exit.
                    for bits in [initial, chord, trailing, 0] {
                        assert_eq!(
                            run(&mut out, &[pad(1, bits), pad(2, chord)], false),
                            [pad(1, 0), pad(2, chord)]
                        );
                    }
                    assert!(out.held.is_empty());
                    assert_eq!(
                        run(&mut out, &[pad(1, chord), pad(2, 0)], false),
                        [pad(1, chord), pad(2, 0)]
                    );
                }
            }
            // The final inspection Guide and the first post-exit partner
            // can occupy successive reports with no sampled overlap.
            let mut out = LauncherOutput::default();
            run(&mut out, &[pad(1, GUIDE)], true);
            assert_eq!(run(&mut out, &[pad(1, partner)], false), [pad(1, 0)]);
            assert_eq!(run(&mut out, &[pad(1, partner)], false), [pad(1, 0)]);
            assert_eq!(run(&mut out, &[pad(1, 0)], false), [pad(1, 0)]);
            assert_eq!(run(&mut out, &[pad(1, partner)], false), [pad(1, partner)]);
        }
    }

    #[test]
    fn w52_guide_exit_absorbs_mixed_new_and_old_partners_not_unrelated_buttons() {
        const GUIDE: u16 = 0x0400;
        const LB: u16 = 0x0100;
        const RB: u16 = 0x0200;
        const BACK: u16 = 0x0020;
        const A: u16 = 0x1000;
        const B: u16 = 0x2000;
        const X: u16 = 0x4000;
        const Y: u16 = 0x8000;
        for (held, newly_pressed) in [
            (LB, RB | BACK | X),
            (RB, A | B | X),
            (BACK, LB | RB),
            (A, LB | B | BACK),
            (X | BACK, LB | RB | A),
        ] {
            let mut out = LauncherOutput::default();
            assert!(run(&mut out, &[pad(1, held)], true).is_empty());
            let everyone = held | newly_pressed;
            assert_eq!(
                run(&mut out, &[pad(1, everyone | GUIDE | Y), pad(2, GUIDE | LB)], false),
                [pad(1, Y), pad(2, GUIDE | LB)]
            );
            // Releasing the Guide and the original held partners cannot
            // reveal one of the absorbed newly pressed partners.
            assert_eq!(
                run(&mut out, &[pad(1, newly_pressed), pad(2, Y)], false),
                [pad(1, 0), pad(2, Y)]
            );
            assert_eq!(run(&mut out, &[pad(1, 0)], false), [pad(1, 0)]);
            assert!(out.held.is_empty());
            assert_eq!(
                run(&mut out, &[pad(1, GUIDE | everyone)], false),
                [pad(1, GUIDE | everyone)]
            );
        }
        // Without Guide involvement, a different fresh shoulder is still
        // ordinary input; the prior shoulder alone is masked.
        let mut out = LauncherOutput::default();
        run(&mut out, &[pad(1, LB)], true);
        assert_eq!(run(&mut out, &[pad(1, LB | RB)], false), [pad(1, RB)]);
        assert_eq!(run(&mut out, &[pad(1, 0)], false), [pad(1, 0)]);
        assert_eq!(run(&mut out, &[pad(1, LB)], false), [pad(1, LB)]);
    }

    #[test]
    fn overlapping_quick_access_reports_are_suppressed_in_both_directions() {
        let misc = LauncherPadSample { misc: true, ..pad(1, 0) };
        let chord = pad(1, 0x1400);
        for (first, second) in [(misc, chord), (chord, misc)] {
            let mut out = LauncherOutput::default();
            run(&mut out, &[first], true);
            assert_eq!(run(&mut out, &[second], false), [pad(1, 0)]);
            assert_eq!(run(&mut out, &[pad(1, 0)], false), [pad(1, 0)]);
            assert_eq!(run(&mut out, &[second], false), [second]);
        }
    }

    #[test]
    fn exit_does_not_block_other_buttons_sticks_or_controllers_on_hotplug() {
        let mut out = LauncherOutput::default();
        let drifting = LauncherPadSample {
            lx: 0.9,
            lt: 1.0,
            ..pad(2, 0x1000)
        };
        assert!(run(&mut out, &[pad(1, 0x1000), drifting], true).is_empty());
        assert!(run(&mut out, &[drifting, pad(3, 0x0400)], true).is_empty());
        let new = LauncherPadSample {
            buttons: 0x1000 | 0x2000,
            ly: -1.,
            ry: 1.,
            rt: 0.8,
            ..drifting
        };
        let expected = LauncherPadSample {
            ry: 1.,
            rt: 0.8,
            ..pad(2, 0x2000)
        };
        assert_eq!(
            run(&mut out, &[pad(1, 0x1000), pad(3, 0), new], false),
            [pad(1, 0x1000), pad(3, 0), expected]
        );
        // Dropping a pad also drops its release guard, even if an ID is reused.
        assert!(run(&mut out, &[], false).is_empty());
        assert!(out.held.is_empty());
        assert_eq!(run(&mut out, &[new], false), [new]);
    }

    #[test]
    fn crossing_the_release_boundary_restores_each_analog_input_independently() {
        let mut out = LauncherOutput::default();
        let pressed = LauncherPadSample {
            lx: 0.7,
            ry: 0.9,
            lt: 0.8,
            rt: 1.,
            ..pad(4, 0)
        };
        assert!(run(&mut out, &[pressed], true).is_empty());
        let settle = LauncherPadSample {
            lx: 0.25,
            lt: 0.20,
            ..pressed
        };
        run(&mut out, &[settle], false);
        let left = LauncherPadSample {
            ry: 0.,
            rt: 0.,
            ..pressed
        };
        assert_eq!(run(&mut out, &[pressed], false), [left]);
        assert_eq!(run(&mut out, &[left], false), [left]);
        assert_eq!(run(&mut out, &[pressed], false), [pressed]);
    }

    #[test]
    fn only_the_open_inspector_receives_samples_and_a_stale_drop_is_harmless() {
        let tap = Tap::new();
        let next = DetectionSnapshot::default();
        let a = Arc::new(AtomicUsize::new(0));
        let b = Arc::new(AtomicUsize::new(0));
        let make = |count: Arc<AtomicUsize>| -> Arc<Listener> {
            Arc::new(move |_| {
                count.fetch_add(1, Ordering::Relaxed);
            })
        };
        let first = tap.attach(make(a.clone()));
        tap.notify(&next);
        let second = tap.attach(make(b.clone()));
        drop(first);
        tap.notify(&next);
        drop(second);
        tap.notify(&next);
        assert!(!tap.enabled.load(Ordering::Acquire));
        assert_eq!((a.load(Ordering::Relaxed), b.load(Ordering::Relaxed)), (1, 1));
    }

    #[test]
    fn hotplug_deduplicates_duplicate_ids_and_sanitizes_non_finite_axes() {
        let mut out = LauncherOutput::default();
        let mut frame = LauncherPadFrame {
            connected: 3,
            pads: vec![
                LauncherPadSample {
                    lx: f32::NAN,
                    ly: f32::INFINITY,
                    rx: f32::NEG_INFINITY,
                    ry: -0.0,
                    lt: -0.5,
                    rt: 1.5,
                    ..pad(1, 0x1000)
                },
                pad(2, 0x8000),
                LauncherPadSample {
                    lx: f32::NAN,
                    lt: -0.0,
                    rt: 1.4,
                    ..pad(1, 0)
                },
            ],
        };
        out.filter(&mut frame, false);
        assert_eq!(frame.connected, 2);
        assert_eq!(frame.pads.len(), 2);
        assert_eq!(frame.pads[0], LauncherPadSample { rt: 1.0, ..pad(1, 0) });
        assert_eq!(frame.pads[0].lt.to_bits(), 0.0_f32.to_bits());
        assert_eq!(frame.pads[1], pad(2, 0x8000));
        // Equal sanitized frames compare equal so PartialEq deduplication never spams duplicates.
        assert_eq!(frame, frame.clone());

        // Duplicate IDs crossing an inspection boundary suppress the surviving sample cleanly.
        let mut inspecting_frame = LauncherPadFrame {
            connected: 2,
            pads: vec![pad(1, 0x2000), pad(1, 0x1000)],
        };
        out.filter(&mut inspecting_frame, true);
        assert_eq!(inspecting_frame.connected, 1);
        assert!(inspecting_frame.pads.is_empty());
        let mut exit_frame = LauncherPadFrame {
            connected: 2,
            pads: vec![pad(1, 0x1000), pad(1, 0x1000)],
        };
        out.filter(&mut exit_frame, false);
        assert_eq!(exit_frame.connected, 1);
        assert_eq!(exit_frame.pads, [pad(1, 0)]);
    }

    #[test]
    fn staggered_misc_to_guide_chord_on_exit_does_not_leak_phantom_guide() {
        let mut out = LauncherOutput::default();
        let misc_only = LauncherPadSample { misc: true, ..pad(1, 0) };
        let misc_and_guide = LauncherPadSample { misc: true, ..pad(1, 0x0400) };
        let guide_and_a = pad(1, 0x1400);

        assert!(run(&mut out, &[misc_only], true).is_empty());
        assert_eq!(run(&mut out, &[misc_and_guide], false), [pad(1, 0)]);
        assert_eq!(run(&mut out, &[guide_and_a], false), [pad(1, 0)]);
        assert_eq!(run(&mut out, &[pad(1, 0)], false), [pad(1, 0)]);
        assert!(out.held.is_empty());
        assert_eq!(run(&mut out, &[pad(1, 0x0400)], false), [pad(1, 0x0400)]);
    }

    #[test]
    fn w53_m29e_same_slot_device_swap_and_swapped_confirm_exit_isolation() {
        const GUIDE: u16 = 0x0400;
        const A: u16 = 0x1000;
        const B: u16 = 0x2000;

        let mut out = LauncherOutput::default();
        let dev_a_held = LauncherPadSample {
            lx: 0.9,
            lt: 0.8,
            ..pad(1, GUIDE | B)
        };
        assert!(run(&mut out, &[dev_a_held], true).is_empty());

        // Same-slot replacement: pad 1 is replaced by pad 2 across exit.
        // Pad 1's held guard must drop and must not suppress pad 2's swapped confirm (B) or A.
        let dev_b_fresh = pad(2, A | B);
        assert_eq!(run(&mut out, &[dev_b_fresh], false), [dev_b_fresh]);
        assert!(out.held.is_empty());

        // Swapped confirm (B) + Quick Access (misc) held during inspection must be masked
        // across exit transitions through Guide | B -> Guide -> neutral.
        let dev_b_misc = LauncherPadSample { misc: true, ..pad(2, B) };
        assert!(run(&mut out, &[dev_b_misc], true).is_empty());
        assert_eq!(run(&mut out, &[pad(2, GUIDE | B)], false), [pad(2, 0)]);
        assert_eq!(run(&mut out, &[pad(2, GUIDE)], false), [pad(2, 0)]);
        assert_eq!(run(&mut out, &[pad(2, 0)], false), [pad(2, 0)]);
        assert!(out.held.is_empty());
        assert_eq!(run(&mut out, &[pad(2, B)], false), [pad(2, B)]);

        // Disconnect with stale buffered sample drops all guards before pad 3 reconnects.
        let mut stale_disconnect = LauncherPadFrame { connected: 0, pads: vec![dev_b_misc] };
        out.filter(&mut stale_disconnect, false);
        assert!(stale_disconnect.pads.is_empty() && out.held.is_empty());
        assert_eq!(run(&mut out, &[pad(3, B)], false), [pad(3, B)]);
    }
    #[test]
    fn w53_m49d_in_flight_physical_report_does_not_replace_virtual_roster() {
        use super::super::{ConnectionKind, ControllerFamily, DetectedController, LiveInput};
        use std::{sync::mpsc, time::Duration};

        let physical = DetectedController {
            id: "synthetic-physical".into(),
            name: "Identical name".into(),
            family: ControllerFamily::Xbox,
            vendor_id: 0x045e,
            product_id: 0x028e,
            connection: ConnectionKind::Wired,
            slot: Some(0),
            battery_percent: None,
            backend: "SDL3",
            has_rumble: true,
            has_gyro: true,
            live: LiveInput { raw_buttons: 0x1000, buttons: 0x1000, ..Default::default() },
        };
        let virtual_pad = DetectedController {
            id: "synthetic-virtual".into(),
            has_gyro: false,
            live: LiveInput { raw_buttons: 0x1000, buttons: 0x2000, ..Default::default() },
            ..physical.clone()
        };
        let (entered_tx, entered_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let finish_rx = Mutex::new(finish_rx);
        let tap = Tap::new();
        let first = tap.attach(Arc::new(move |report| {
            assert_eq!(report.controllers.len(), 2);
            assert_eq!(report.controllers[0].id, "synthetic-physical");
            assert!(report.controllers[0].has_gyro);
            entered_tx.send(()).unwrap();
            finish_rx.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        std::thread::scope(|scope| {
            let mixed = DetectionSnapshot {
                controllers: vec![physical, virtual_pad.clone()],
                ..Default::default()
            };
            let publisher_tap = &tap;
            let publisher = scope.spawn(move || publisher_tap.notify(&mixed));
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let (seen_tx, seen_rx) = mpsc::channel();
            let second = tap.attach(Arc::new(move |report| {
                let observed: Vec<_> = report.controllers.iter()
                    .map(|p| (p.id.clone(), p.has_gyro, p.live.raw_buttons, p.live.buttons))
                    .collect();
                seen_tx.send(observed).unwrap();
            }));
            drop(first);
            // Once the physical pad is gone, its still-running callback is
            // not the new visit's source, even with equal model and slot.
            let survivor = DetectionSnapshot {
                controllers: vec![virtual_pad],
                ..Default::default()
            };
            tap.notify(&survivor);
            finish_tx.send(()).unwrap();
            publisher.join().unwrap();
            // An in-flight callback may complete; only the new subscription
            // sees future reports and gets the virtual pad's own labels.
            tap.notify(&survivor);
            for _ in 0..2 {
                assert_eq!(
                    seen_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                    [("synthetic-virtual".into(), false, 0x1000, 0x2000)]
                );
            }
            drop(second);
            assert!(!tap.enabled.load(Ordering::Acquire));
        });
    }
}
