//! Transient opt-in for the otherwise unpaired Odin Deck. Never borrow
//! another controller's virtual pad, identity, activation or calibration.
use crate::pads::{
    self,
    gyro::{GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState},
};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

type Key = (u64, u64, u32, u64); // account, login, app, launch
type Live = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Copy)]
struct Selection {
    key: Key,
    generation: u64,
    config: GyroConfig,
}

struct Arm {
    selection: Selection,
    live: Option<Live>,
    // A new compositor grant may renew focus, never follow a replacement
    // process, surface or seat with the old selection.
    target: Option<(String, u32, u32)>,
}

static ARMED: Mutex<Option<Arm>> = Mutex::new(None);
static ELIGIBLE: AtomicU64 = AtomicU64::new(0);

// Isolate this sampler from the unrelated SDL/evdev roster. In particular,
// a virtual Xbox poll must neither claim nor renew this endpoint.
fn output() -> &'static Mutex<pads::GyroOutputState> {
    static STATE: OnceLock<Mutex<pads::GyroOutputState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(Default::default()))
}

fn matches_reader(generation: u64, key: Key) -> bool {
    generation != 0
        && u32::try_from(generation).is_ok()
        && key.0 != 0
        && key.1 != 0
        && key.2 != 0
        && key.3 != 0
        && ELIGIBLE.load(Ordering::Acquire) == generation
        && super::odin_gyro_generation() == Some(generation)
        && pads::vpad_active()
        && crate::input_config::active_game_app_id() == key.2
}

/// Whether the already verified, sole managed motion source can be chosen.
/// This is not foreground authorization.
pub fn odin_gyro_game_available(generation: u64, key: Key) -> bool {
    matches_reader(generation, key)
        && pads::settings_lock()
            .lock()
            .is_ok_and(|s| s.families.generic && s.calibration.gyro_enabled)
}

fn supported(c: GyroConfig) -> bool {
    c.behavior == GyroBehavior::AsMouse
        && c == c.clamped()
        && match c.activation {
            GyroActivation::AlwaysOn
            | GyroActivation::LeftTriggerPull
            | GyroActivation::RightTriggerPull => true,
            GyroActivation::ButtonHold => button(c.activation_button_mask).is_some(),
            _ => false,
        }
}

fn button(mask: u16) -> Option<u8> {
    // InputPlumber v0.83.0 steam_deck/hid_report.rs byte 8, msb0.
    Some(match mask {
        0x1000 => 0x80,
        0x4000 => 0x40,
        0x2000 => 0x20,
        0x8000 => 0x10,
        0x0100 => 0x08,
        0x0200 => 0x04,
        _ => return None,
    })
}

// Reduce only the explicitly selected channel to a gate. Do not keep
// button bits, trigger values or parse any other input.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn gate(c: GyroConfig, bytes: &[u8]) -> Option<GyroTriggerState> {
    if bytes.len() != 64 || bytes[..4] != [1, 0, 9, 64] || !supported(c) {
        return None;
    }
    let mut t = GyroTriggerState::default();
    match c.activation {
        GyroActivation::AlwaysOn => {}
        GyroActivation::ButtonHold => {
            t.button_hold = bytes[8] & button(c.activation_button_mask)? != 0
        }
        GyroActivation::LeftTriggerPull | GyroActivation::RightTriggerPull => {
            let left = c.activation == GyroActivation::LeftTriggerPull;
            let i = if left { 44 } else { 46 };
            let raw = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
            if raw > 32767 {
                return None;
            }
            let pressed = if f32::from(raw) / 32767. >= c.trigger_threshold {
                1.
            } else {
                0.
            };
            if left {
                t.left_trigger = pressed;
            } else {
                t.right_trigger = pressed;
            }
        }
        _ => return None,
    }
    Some(t)
}

fn retire(arm: &mut Option<Arm>) {
    if arm.take().is_some()
        && let Ok(mut out) = output().lock()
    {
        out.clear();
        out.endpoint = None;
    }
}

/// Explicit, non-persistent selection. No game report is processed until
/// the launcher separately grants a current target-bound foreground lease.
pub fn odin_gyro_game_enable(generation: u64, key: Key, config: GyroConfig) -> bool {
    let Ok(mut arm) = ARMED.lock() else {
        return false;
    };
    if !supported(config) || !odin_gyro_game_available(generation, key) {
        return false;
    }
    retire(&mut arm);
    *arm = Some(Arm {
        selection: Selection {
            generation,
            key,
            config,
        },
        live: None,
        target: None,
    });
    true
}

pub fn odin_gyro_game_enabled(generation: u64, key: Key) -> Option<GyroConfig> {
    let arm = ARMED.lock().ok()?;
    let s = arm.as_ref()?.selection;
    (s.key == key && s.generation == generation && odin_gyro_game_available(generation, key))
        .then_some(s.config)
}

pub fn odin_gyro_game_disable() {
    if let Ok(mut arm) = ARMED.lock() {
        retire(&mut arm);
    }
}

/// Called by the existing game observer only after it verifies a live target.
pub fn odin_gyro_game_endpoint(key: Key) -> Option<pads::GyroInputEndpoint> {
    let mut arm = ARMED.lock().ok()?;
    let s = arm.as_ref()?.selection;
    if s.key != key || !odin_gyro_game_available(s.generation, key) {
        retire(&mut arm);
        return None;
    }
    let device = u32::try_from(s.generation).ok()?;
    let id = format!("odin-deck-motion:{}", s.generation);
    let mut out = output().lock().ok()?;
    out.observe(key.2, device, &id, true);
    out.endpoint.as_ref().map(|(e, _)| e.clone())
}

fn same_target(
    current: Option<&(String, u32, u32)>,
    (instance, surface, seat): (&str, u32, u32),
) -> bool {
    !instance.is_empty()
        && surface != 0
        && seat != 0
        && current.is_none_or(|(i, s, t)| i == instance && *s == surface && *t == seat)
}

pub fn authorize_odin_gyro_game(
    key: Key,
    device: &pads::GyroInputEndpoint,
    target: (&str, u32, u32),
    sink: pads::GyroTargetRelativeSink,
    live: Live,
) -> Option<pads::GyroForegroundLease> {
    let mut arm = ARMED.lock().ok()?;
    if !same_target(arm.as_ref()?.target.as_ref(), target) {
        retire(&mut arm);
        return None;
    }
    let arm = arm.as_mut()?;
    let s = arm.selection;
    if key != s.key
        || s.generation != u64::from(device.device_generation)
        || device.app != key.2
        || !odin_gyro_game_available(s.generation, key)
        || !live()
    {
        return None;
    }
    let lease = pads::authorize_gyro_output(
        output(),
        key.2,
        key.3,
        device.device_generation,
        &device.id,
        Some(sink),
    )?;
    arm.target = Some((target.0.to_owned(), target.1, target.2));
    arm.live = Some(live);
    Some(lease)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn roster(generation: Option<u64>) -> bool {
    ELIGIBLE.store(generation.unwrap_or(0), Ordering::Release);
    let Ok(mut arm) = ARMED.lock() else {
        return false;
    };
    if let Some(s) = arm.as_ref().map(|a| a.selection) {
        if Some(s.generation) == generation && matches_reader(s.generation, s.key) {
            return true;
        }
        retire(&mut arm);
    }
    false
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn pause() {
    if let Ok(mut out) = output().lock() {
        out.clear();
        out.endpoint = None;
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod motion {
    use super::*;
    use crate::pads::gyro::{AimStream, MotionClock, TimedRate};
    use crate::pads::odin_gyro::evidence::{HostEvents, Reports};
    use std::time::Duration;

    #[derive(Default)]
    pub(crate) struct Lane {
        epoch: Option<u64>,
        reports: Reports,
        events: HostEvents,
        aim: AimStream,
        scope: Option<(u64, u64, MotionClock)>,
        changed: Option<Instant>,
    }

    impl Lane {
        fn consume(
            &mut self,
            s: Selection,
            out: &mut pads::GyroOutputState,
            now: Instant,
            trigger: Option<GyroTriggerState>,
            sample: Option<super::super::OdinGyroSample>,
        ) {
            let Some(t) = trigger.filter(|_| sample.is_none_or(|v| v.generation == s.generation))
            else {
                out.cancel_pending_relative();
                self.aim.retire_live();
                self.scope = None;
                self.changed = None;
                return;
            };
            let clock = MotionClock::OdinHost(s.generation);
            let raw = sample.filter(|v| {
                v.generation == s.generation
                    && v.host_event_ns != 0
                    && now
                        .checked_duration_since(v.received_at)
                        .is_some_and(|age| age < Duration::from_millis(20))
            });
            // Identical forwarded states never produce motion. Also do not
            // integrate over a quiet interval when a new change does arrive.
            if self.changed.is_some_and(|last| {
                now.saturating_duration_since(last) >= Duration::from_millis(20)
            }) {
                self.aim.reset_motion();
                self.changed = None;
            }
            if raw.is_some() {
                self.changed = Some(now);
            }
            let Some(id) = out
                .endpoint
                .as_ref()
                .filter(|(e, _)| e.device_generation == s.generation as u32 && e.app == s.key.2)
                .map(|(e, _)| e.id.clone())
            else {
                out.clear();
                *self = Self::default();
                return;
            };
            let (target, current) = out.prepare_aim_scope(
                &mut self.aim,
                &mut self.scope,
                s.key.2,
                s.generation as u32,
                &id,
                true,
                Some(clock),
                raw.is_some(),
                Some(s.config),
                t,
            );
            let admitted =
                self.aim
                    .admit_scoped_live(self.scope.is_some(), current, raw.is_some(), t);
            let samples = raw.into_iter().map(|v| TimedRate {
                clock,
                ns: v.host_event_ns,
                degrees_per_second: v.degrees_per_second,
            });
            if !out.drive_relative(&mut self.aim, target.as_ref(), admitted, t, samples) {
                self.scope = None;
            }
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn poll(
            &mut self,
            generation: u64,
            file: &mut std::fs::File,
            current: impl Fn() -> bool,
        ) -> Option<Option<(super::super::OdinGyroStatus, Instant)>> {
            use std::os::fd::AsRawFd;
            let arm = ARMED.lock().ok()?;
            let mut out = output().lock().ok()?;
            let Some(arm) = arm
                .as_ref()
                .filter(|a| a.selection.generation == generation)
            else {
                if self.epoch.is_some() {
                    *self = Self::default();
                }
                return Some(None);
            };
            let s = arm.selection;
            let valid = || {
                current()
                    && !pads::inspection::active()
                    && odin_gyro_game_available(generation, s.key)
                    && arm.live.as_ref().is_some_and(|live| live())
            };
            let Some(epoch) = out
                .target
                .as_ref()
                .filter(|t| {
                    t.session == s.key.3
                        && t.app == s.key.2
                        && t.device == generation as u32
                        && t.relative.is_some()
                        && t.expires > Instant::now()
                        && valid()
                })
                .map(|t| t.epoch)
            else {
                if self.epoch.is_some() {
                    *self = Self::default();
                }
                out.clear();
                return Some(None);
            };
            if self.epoch != Some(epoch) {
                *self = Self::default();
                self.epoch = Some(epoch);
                self.aim
                    .configure(s.key.2, Some(s.config), Default::default());
                // Throw away the entire pre-focus queue before activation.
                return self.reports.drain(file, Instant::now()).map(Some);
            }
            let mut fd = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let start = Instant::now();
            // SAFETY: one initialized borrowed descriptor, no wait.
            let n = unsafe { libc::poll(&mut fd, 1, 0) };
            if n == 0 {
                self.reports.quiet(start);
                out.settle_relative(start, false);
                return Some(Some(self.reports.status(start)));
            }
            if n != 1 || fd.revents != libc::POLLIN {
                return None;
            }
            let ready = Instant::now();
            let ns = pads::platform::motion_monotonic_ns()?;
            let status = self.reports.drain_game(file, ready, s.config)?;
            let now = Instant::now();
            if !self
                .events
                .observe(&mut self.reports, generation, ready, ns, now)
            {
                return None;
            }
            let sample = self.events.take(generation, now);
            let trigger = self.reports.game_trigger.take();
            if !valid()
                || out
                    .target
                    .as_ref()
                    .is_none_or(|t| t.expires <= Instant::now())
            {
                out.clear();
                *self = Self::default();
                return Some(None);
            }
            self.consume(s, &mut out, now, trigger, sample);
            Some(Some(status))
        }
    }
    #[cfg(test)]
    pub(in crate::pads::odin_gyro) mod checks {
        use super::*;
        use crate::pads::OdinGyroSample;
        use std::sync::{atomic::AtomicBool, mpsc};

        fn config() -> GyroConfig {
            GyroConfig {
                behavior: GyroBehavior::AsMouse,
                activation: GyroActivation::ButtonHold,
                activation_button_mask: 0x1000,
                sensitivity: 2.,
                deadzone_deg_s: 5.,
                mouse_counts_per_deg: 3.,
                ..Default::default()
            }
        }
        fn packet() -> [u8; 64] {
            let mut p = [0; 64];
            p[..4].copy_from_slice(&[1, 0, 9, 64]);
            p
        }

        pub(in crate::pads::odin_gyro) fn check_gate() {
            let mut p = packet();
            let mut c = config();
            for (button, bit) in [
                (0x1000, 128),
                (0x2000, 32),
                (0x4000, 64),
                (0x8000, 16),
                (0x0100, 8),
                (0x0200, 4),
            ] {
                c.activation_button_mask = button;
                p[8] = bit;
                assert!(c.activation_active(gate(c, &p).unwrap()));
                p[8] = !bit;
                assert!(!c.activation_active(gate(c, &p).unwrap()));
            }
            c.activation_button_mask = 0x3000;
            assert!(gate(c, &p).is_none());
            c = config();
            for mode in [GyroActivation::StickTouch, GyroActivation::BackPaddle] {
                c.activation = mode;
                assert!(gate(c, &p).is_none());
            }
            c.activation = GyroActivation::LeftTriggerPull;
            c.trigger_threshold = 0.5;
            p[44..46].copy_from_slice(&16383u16.to_le_bytes());
            p[46..48].copy_from_slice(&16384u16.to_le_bytes());
            assert!(!c.activation_active(gate(c, &p).unwrap()));
            c.activation = GyroActivation::RightTriggerPull;
            assert!(c.activation_active(gate(c, &p).unwrap()));
            p[47] = 128;
            assert!(gate(c, &p).is_none());
            c.activation = GyroActivation::AlwaysOn;
            assert!(gate(c, &p[..63]).is_none());
            c.behavior = GyroBehavior::AsRightStick;
            assert!(!supported(c));
        }

        pub(in crate::pads::odin_gyro) fn check_relative() {
            let bound = ("fixture".to_owned(), 7, 8);
            assert!(same_target(None, ("fixture", 7, 8)));
            assert!(same_target(Some(&bound), ("fixture", 7, 8)));
            for other in [("replaced", 7, 8), ("fixture", 9, 8), ("fixture", 7, 9)] {
                assert!(!same_target(Some(&bound), other));
            }
            let mut out = pads::GyroOutputState::default();
            let s = Selection {
                config: config(),
                generation: 7,
                key: (1, 2, 3, 4),
            };
            let mut lane = Lane::default();
            lane.aim.configure(3, Some(s.config), Default::default());
            let (tx, rx) = mpsc::channel();
            let sink = Arc::new(move |x: i32, y: i32| {
                tx.send((x, y)).unwrap();
                let (ack, proof) = mpsc::sync_channel(1);
                let now = Instant::now();
                ack.send(Some(now)).unwrap();
                Some(pads::GyroRelativePending::new(
                    now + Duration::from_secs(2),
                    proof,
                    Arc::new(AtomicBool::new(true)),
                ))
            });
            let now = Instant::now();
            out.observe(3, 7, "fixture", true);
            out.target = Some(pads::GyroOutputTarget {
                epoch: 1,
                session: 4,
                app: 3,
                device: 7,
                id: "fixture".into(),
                expires: now + Duration::from_secs(10),
                relative: Some(sink),
            });
            let mut next = 0u64;
            let mut tick =
                |out: &mut pads::GyroOutputState, pressed: bool, generation: u64, y: f32| {
                    next += 1u64;
                    let at = now + Duration::from_millis(10 * next);
                    let sample = OdinGyroSample {
                        generation,
                        received_at: at,
                        host_event_ns: 10_000_000 * next,
                        degrees_per_second: [0., y, 0.],
                    };
                    let mut p = packet();
                    if pressed {
                        p[8] = 128;
                    }
                    lane.consume(s, out, at, gate(s.config, &p), Some(sample));
                };
            for _ in 0..4 {
                tick(&mut out, false, 7, -105.);
            }
            tick(&mut out, true, 7, -105.);
            tick(&mut out, true, 7, -105.);
            assert!(rx.try_recv().is_err());
            tick(&mut out, true, 7, -105.);
            assert_eq!(rx.try_recv().unwrap(), (6, 0)); // (105 - 5) * 2 * 3 * .01
            tick(&mut out, true, 7, -4.);
            tick(&mut out, false, 7, -105.);
            tick(&mut out, true, 7, -105.);
            tick(&mut out, true, 8, -105.);
            out.target.as_mut().unwrap().epoch = 2;
            tick(&mut out, true, 7, -105.);
            tick(&mut out, true, 7, -105.);
            out.clear();
            tick(&mut out, true, 7, -105.);
            assert!(rx.try_recv().is_err());
        }
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use motion::Lane;
