//! A raw backlight lease owned by one authenticated native HDR session. The
//! caller supplies verified transitions; this module never decides visibility.
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use crate::odin_resume::recovery::{ODIN3_DSI_BACKLIGHT_DEVICE, build_logind_set_brightness_cmd};

#[derive(Clone, Debug, Eq, PartialEq)]
struct PanelId {
    // Kernel objects, not just reusable class symlink names.
    light: (u64, u64),
    connector: (u64, u64),
    max: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Sample {
    id: PanelId,
    // brightness is the requested register; actual_brightness is the readback.
    raw: u32,
    actual: u32,
}

enum Write {
    NotSent,
    Acknowledged,
    Unconfirmed,
}

trait Panel {
    fn read(&self) -> Option<Sample>;
    // Recheck the expected device and register immediately before issuing a
    // single write. logind has no compare-and-set operation.
    fn set_if(&mut self, expected: &Sample, value: u32) -> Write;
}

#[derive(PartialEq)]
enum State {
    Ready,
    Raised,
    // The request might have reached logind before the client timed out.
    // Never raise again; OFF/Drop may only undo the exact attempted value.
    RecoveryOnly,
    Disabled,
}

struct Lease<P: Panel> {
    panel: P,
    target: u32,
    baseline: Option<Sample>,
    state: State,
}

impl<P: Panel> Lease<P> {
    fn new(panel: P, target: u32) -> Self {
        Self {
            panel,
            target,
            baseline: None,
            state: if target == 0 {
                State::Disabled
            } else {
                State::Ready
            },
        }
    }

    fn on(&mut self) {
        if self.state == State::Disabled || self.state == State::RecoveryOnly {
            return;
        }
        let Some(now) = self.panel.read() else {
            self.state = if self.state == State::Raised {
                State::RecoveryOnly
            } else {
                State::Disabled
            };
            return;
        };
        if self.state == State::Raised {
            if self.baseline.as_ref().is_none_or(|b| b.id != now.id) || now.raw != self.target {
                // User takeover or a replacement device: never undo their write.
                self.state = State::Disabled;
            } else if now.actual != self.target {
                self.state = State::RecoveryOnly;
                self.off();
            }
            return;
        }
        if now.raw == 0
            || now.actual != now.raw
            || self.target <= now.raw
            || self.target > now.id.max
            || self.target > now.raw.saturating_mul(3)
            || self.baseline.as_ref().is_some_and(|b| b != &now)
        {
            self.state = State::Disabled;
            return;
        }
        self.baseline = Some(now.clone());
        let written = self.panel.set_if(&now, self.target);
        if matches!(written, Write::NotSent) {
            self.state = State::Disabled;
            return;
        }

        self.state = State::RecoveryOnly;
        if let Some(after) = self.panel.read() {
            if after.id != now.id || (after.raw != self.target && after.raw != now.raw) {
                self.state = State::Disabled;
            } else if after.raw == self.target {
                if matches!(written, Write::Acknowledged) && after.actual == self.target {
                    self.state = State::Raised;
                } else {
                    // Includes reply loss / partial success. Roll back only a
                    // demonstrably applied request. Never retry the increase.
                    self.off();
                }
            }
        }
    }

    fn off(&mut self) {
        if self.state != State::Raised && self.state != State::RecoveryOnly {
            return;
        }
        let rearm = self.state == State::Raised;
        self.state = State::Disabled;
        let (Some(base), Some(now)) = (&self.baseline, self.panel.read()) else {
            return;
        };
        if now.id != base.id || now.raw != self.target {
            return;
        }
        // Even if the call times out, do not repeat it or rearm. A confirmed
        // restore must read back the original requested AND actual level.
        let result = self.panel.set_if(&now, base.raw);
        let after = self.panel.read();
        if rearm && matches!(result, Write::Acknowledged) && after.as_ref() == Some(base) {
            self.state = State::Ready;
        }
    }
}

impl<P: Panel> Drop for Lease<P> {
    fn drop(&mut self) {
        self.off();
    }
}

pub(super) struct Headroom(Lease<Native>);

impl Headroom {
    pub(super) fn new(target_raw: u32) -> Self {
        Self(Lease::new(Native { session: None }, target_raw))
    }

    pub(super) fn on(&mut self) {
        self.0.on();
    }

    pub(super) fn off(&mut self) {
        self.0.off();
    }
}
// Dropping Headroom drops its Lease and runs the identical off() path.

struct Native {
    session: Option<String>,
}

impl Native {
    fn object(path: &Path) -> Option<(u64, u64)> {
        let m = fs::metadata(path).ok()?;
        m.is_dir().then(|| (m.dev(), m.ino()))
    }

    fn number(path: &Path) -> Option<u32> {
        let text = fs::read_to_string(path).ok()?;
        let s = text.trim();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }

    fn active_connector() -> Option<(u64, u64)> {
        let mut one = None;
        for entry in fs::read_dir("/sys/class/drm").ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some(card) = name
                .to_str()?
                .strip_suffix("-DSI-1")
                .and_then(|s| s.strip_prefix("card"))
            else {
                continue;
            };
            if card.is_empty() || !card.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if one.is_some() {
                return None;
            }
            let path = entry.path();
            if fs::read_to_string(path.join("status")).ok()?.trim() != "connected"
                || fs::read_to_string(path.join("enabled")).ok()?.trim() != "enabled"
            {
                return None;
            }
            one = Some(Self::object(&path)?);
        }
        one
    }

    // A synchronous, noninteractive system-bus operation with BOTH a bus
    // deadline and a wall deadline (including connect/auth). No shell, service,
    // polling loop, device write fallback, or environment-selected bus address.
    fn bus(args: &[String]) -> Option<Output> {
        Command::new("/usr/bin/timeout")
            .args([
                "--signal=KILL",
                "0.8s",
                "/usr/bin/busctl",
                "--timeout=400ms",
                "--allow-interactive-authorization=no",
                "--no-pager",
            ])
            .args(args)
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .ok()
    }

    fn property(object: &str, interface: &str, property: &str) -> Option<String> {
        let args = [
            "--system",
            "get-property",
            "org.freedesktop.login1",
            object,
            interface,
            property,
        ];
        let out = Self::bus(&args.map(String::from))?;
        if !out.status.success() || out.stdout.len() > 512 {
            return None;
        }
        Some(String::from_utf8(out.stdout).ok()?.trim().to_owned())
    }

    fn active_session() -> Option<String> {
        // A transient systemd --user service has no login1 /session/self.
        // Resolve the caller's /auto display session, then pin the seat0 active
        // session's real object for SetBrightness (not a mutable alias).
        const AUTO: &str = "/org/freedesktop/login1/session/auto";
        const SESSION: &str = "org.freedesktop.login1.Session";
        let auto = Self::property(AUTO, SESSION, "Id")?;
        let id = auto.strip_prefix("s \"")?.strip_suffix('"')?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return None;
        }
        let active = Self::property(
            "/org/freedesktop/login1/seat/seat0",
            "org.freedesktop.login1.Seat",
            "ActiveSession",
        )?;
        let (active_id, object) = active
            .strip_prefix("(so) \"")?
            .strip_suffix('"')?
            .split_once("\" \"")?;
        let name = object.strip_prefix("/org/freedesktop/login1/session/")?;
        if id != active_id
            || name.is_empty()
            || name == "auto"
            || name == "self"
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return None;
        }
        if Self::property(object, SESSION, "Active")? != "b true" {
            return None;
        }
        // SAFETY: getuid has no preconditions; the elevated case is rejected by read().
        let uid = unsafe { libc::getuid() };
        let user = Self::property(object, SESSION, "User")?;
        let (typed_uid, user_obj) = user.split_once(" \"")?;
        if typed_uid != format!("(uo) {uid}")
            || !user_obj.starts_with("/org/freedesktop/login1/user/")
        {
            return None;
        }
        Some(object.to_owned())
    }
}

impl Panel for Native {
    fn read(&self) -> Option<Sample> {
        // SAFETY: both uid getters have no preconditions.
        if unsafe { libc::getuid() == 0 || libc::getuid() != libc::geteuid() } {
            return None;
        }
        let connector = Self::active_connector()?;
        let mut devices = fs::read_dir("/sys/class/backlight").ok()?;
        let entry = devices.next()?.ok()?;
        if devices.next().is_some()
            || entry.file_name() != std::ffi::OsStr::new(ODIN3_DSI_BACKLIGHT_DEVICE)
        {
            return None;
        }
        let path = entry.path();
        let light = Self::object(&path)?;
        let max = Self::number(&path.join("max_brightness"))?;
        let raw = Self::number(&path.join("brightness"))?;
        let actual = Self::number(&path.join("actual_brightness"))?;
        if raw > max || actual > max || max == 0 || Self::object(&path)? != light {
            return None;
        }
        Some(Sample {
            id: PanelId {
                light,
                connector,
                max,
            },
            raw,
            actual,
        })
    }

    fn set_if(&mut self, expected: &Sample, value: u32) -> Write {
        let Some(session) = Self::active_session() else {
            return Write::NotSent;
        };
        if self.session.as_ref().is_some_and(|s| s != &session)
            || value == 0
            || value > expected.id.max
            || self.read().as_ref() != Some(expected)
        {
            return Write::NotSent;
        }
        let Ok(mut command) = build_logind_set_brightness_cmd(ODIN3_DSI_BACKLIGHT_DEVICE, value)
        else {
            return Write::NotSent;
        };
        // Preserve the exact validated recovery-site interface, device and
        // method. Replace only the checked alias with its resolved active
        // session so a concurrent display-session switch cannot retarget it.
        let Some(object) = command.args.get_mut(3) else {
            return Write::NotSent;
        };
        if object.as_str() != "/org/freedesktop/login1/session/auto" {
            return Write::NotSent;
        }
        object.clone_from(&session);
        self.session = Some(session);
        match Self::bus(&command.args) {
            None => Write::NotSent,
            Some(o) if o.status.success() => Write::Acknowledged,
            Some(_) => Write::Unconfirmed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    #[derive(Clone)]
    struct Fake {
        live: Rc<RefCell<Option<Sample>>>,
        writes: Rc<RefCell<Vec<u32>>>,
        // 0 = success; 1 = applied but reply lost; 2 = not applied; 3 = refused.
        mode: Rc<Cell<u8>>,
    }
    impl Fake {
        fn new() -> Self {
            Self {
                live: Rc::new(RefCell::new(Some(Sample {
                    id: PanelId {
                        light: (1, 5),
                        connector: (1, 8),
                        max: 4095,
                    },
                    raw: 1041,
                    actual: 1041,
                }))),
                writes: Default::default(),
                mode: Default::default(),
            }
        }
        fn raw(&self, n: u32) {
            let mut s = self.live.borrow_mut();
            let s = s.as_mut().unwrap();
            s.raw = n;
            s.actual = n;
        }
    }
    impl Panel for Fake {
        fn read(&self) -> Option<Sample> {
            self.live.borrow().clone()
        }
        fn set_if(&mut self, expected: &Sample, value: u32) -> Write {
            if self.read().as_ref() != Some(expected) || self.mode.get() == 3 {
                return Write::NotSent;
            }
            self.writes.borrow_mut().push(value);
            let mode = self.mode.replace(0);
            if mode != 2 {
                self.raw(value);
            }
            if mode == 0 {
                Write::Acknowledged
            } else {
                Write::Unconfirmed
            }
        }
    }

    #[test]
    fn verified_edges_are_idempotent_and_drop_restores() {
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        l.off();
        l.on();
        l.on();
        l.off();
        l.off();
        l.on();
        drop(l);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041, 3123, 1041]);
    }
    #[test]
    fn user_and_device_takeover_never_rearm_or_restore() {
        for replace in [false, true] {
            let f = Fake::new();
            let mut l = Lease::new(f.clone(), 2400);
            l.on();
            if replace {
                f.live.borrow_mut().as_mut().unwrap().id.light.1 += 1;
            } else {
                f.raw(1900);
            }
            l.off();
            l.on();
            drop(l);
            assert_eq!(&*f.writes.borrow(), &[2400]);
        }
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 2300);
        l.on();
        l.off();
        f.raw(1200);
        l.on();
        drop(l);
        assert_eq!(&*f.writes.borrow(), &[2300, 1041]);
    }
    #[test]
    fn refuses_zero_over_budget_inactive_or_unacknowledged_writes() {
        for target in [0, 900, 3124, 4096] {
            let f = Fake::new();
            Lease::new(f.clone(), target).on();
            assert!(f.writes.borrow().is_empty());
        }
        let f = Fake::new();
        f.mode.set(3);
        Lease::new(f.clone(), 2200).on();
        assert!(f.writes.borrow().is_empty());
        *f.live.borrow_mut() = None;
        Lease::new(f.clone(), 2200).on();
        assert!(f.writes.borrow().is_empty());
    }
    #[test]
    fn lost_reply_rolls_back_only_if_target_really_changed() {
        for (mode, expected) in [(1, vec![2090, 1041]), (2, vec![2090])] {
            let f = Fake::new();
            f.mode.set(mode);
            let mut l = Lease::new(f.clone(), 2090);
            l.on();
            l.on();
            l.off();
            drop(l);
            assert_eq!(*f.writes.borrow(), expected);
        }
    }
}
