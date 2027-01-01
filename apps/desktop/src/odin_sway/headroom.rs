//! A raw backlight lease owned by one authenticated native HDR session. The
//! caller supplies verified transitions; this module never decides visibility.
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::process::{Command, Stdio};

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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    Unavailable, // a read failed; not evidence that the original object is gone
    Changed,     // positive mismatch: ownership is permanently lost
}

#[derive(Clone, Copy)]
enum Write {
    Cancelled, // the final edge guard declined, before issuing the raise
    NotSent,   // transient failure known to precede dispatch
    Changed,
    Acknowledged,
    Unconfirmed, // once dispatched, never assume a failed reply means not sent
}

trait Panel {
    fn read(&self, expected: Option<(&PanelId, u32)>) -> Result<Sample, Fault>;
    fn allows(&self, _base: &Sample, _target: u32) -> bool {
        true
    }
    fn set_if(&mut self, expected: &Sample, value: u32, valid: &dyn Fn() -> bool) -> Write;
    fn raised(&self, id: &PanelId) -> bool;
    fn revoked(&self);
}

#[derive(Clone, Copy, PartialEq)]
enum Return {
    Normal,
    Retire, // no more raises, even if rollback succeeds
    Last,   // one independent OFF/Drop left, only for a provably unsent rollback
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ready,
    Raised(Return), // acknowledged + read back + journalled; revoke exactly once on exit
    ReturnOnly(bool), // no published raise; bool = already deferred once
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
        // A later ON can only compare against this snapshot, never adopt a new one.
        let baseline = panel.read(None).ok().filter(|b| {
            b.raw != 0
                && b.actual == b.raw
                && target > b.raw
                && target <= b.id.max
                && target <= b.raw.saturating_mul(3)
                && panel.allows(b, target)
        });
        let state = if baseline.is_some() {
            State::Ready
        } else {
            State::Disabled
        };
        Self {
            panel,
            target,
            baseline,
            state,
        }
    }

    fn read_at(&self, raw: u32) -> Result<Sample, Fault> {
        let base = self.baseline.as_ref().ok_or(Fault::Changed)?;
        self.panel.read(Some((&base.id, raw)))
    }

    fn finish(&mut self, rearm: bool) {
        if matches!(self.state, State::Raised(_)) {
            self.panel.revoked();
        }
        self.state = if rearm { State::Ready } else { State::Disabled };
    }

    fn on(&mut self, valid: &dyn Fn() -> bool) {
        match self.state {
            State::Ready if !valid() => return,
            State::Ready => {}
            State::Raised(Return::Normal) => {
                if !valid() {
                    self.off();
                    return;
                }
                match self.read_at(self.target) {
                    Ok(now)
                        if now.raw != self.target
                            || self.baseline.as_ref().is_none_or(|b| b.id != now.id) =>
                    {
                        self.finish(false)
                    }
                    Ok(now) if now.actual != self.target => {
                        self.state = State::Raised(Return::Retire);
                        self.off();
                    }
                    Err(Fault::Changed) => self.finish(false),
                    Err(Fault::Unavailable) => self.state = State::Raised(Return::Retire),
                    Ok(_) => {}
                }
                return;
            }
            _ => return,
        }
        let Some(base) = &self.baseline else {
            self.finish(false);
            return;
        };
        let Ok(now) = self.read_at(base.raw) else {
            self.finish(false);
            return;
        };
        if base != &now {
            self.finish(false);
            return;
        }
        let written = self.panel.set_if(&now, self.target, valid);
        match written {
            Write::Cancelled => return,
            Write::Changed | Write::NotSent => {
                self.finish(false);
                return;
            }
            Write::Acknowledged | Write::Unconfirmed => {}
        }
        self.state = State::ReturnOnly(false);
        match self.read_at(self.target) {
            Ok(after) if after.id == now.id && after.raw == self.target => {
                if matches!(written, Write::Acknowledged)
                    && after.actual == self.target
                    && self.panel.raised(&after.id)
                {
                    self.state = State::Raised(Return::Normal);
                    if !valid() {
                        self.off();
                    }
                } else {
                    // Lost reply/partial write or undelivered raise receipt: only return.
                    self.off();
                }
            }
            Err(Fault::Unavailable) => self.off(), // immediately attempt a conditional return; no blind write
            _ => self.finish(false),
        }
    }

    // A menu receipt is a fresh observation, not an acknowledgement of enqueue,
    // logind acceptance, LUT removal, or a previous menu generation.
    fn pause_readback(&mut self) -> bool {
        self.off();
        let Some(base) = &self.baseline else { return false };
        let Ok(now) = self.panel.read(None) else { return false };
        if now.id != base.id || now.actual != now.raw { return false; }
        if &now == base {
            return matches!(self.state, State::Ready | State::Disabled);
        }
        // Only a stable different value on the *same* panel proves a user
        // takeover. Never write it or rearm on it; unresolved dispatch is not proof.
        if now.raw != self.target && matches!(self.state, State::Ready | State::Disabled) {
            self.finish(false);
            return true;
        }
        false
    }

    fn defer_unsent(&mut self) {
        match self.state {
            State::Raised(Return::Normal | Return::Retire) => {
                self.state = State::Raised(Return::Last)
            }
            State::ReturnOnly(false) => self.state = State::ReturnOnly(true),
            _ => self.finish(false),
        }
    }

    fn off(&mut self) {
        if !matches!(self.state, State::Raised(_) | State::ReturnOnly(_)) {
            return;
        }
        let rearm = self.state == State::Raised(Return::Normal);
        let now = match self.read_at(self.target) {
            Err(Fault::Unavailable) => {
                self.defer_unsent();
                return;
            }
            Err(Fault::Changed) => {
                self.finish(false);
                return;
            }
            Ok(s) => s,
        };
        let Some(base) = &self.baseline else {
            self.finish(false);
            return;
        };
        if now.id != base.id || now.raw != self.target {
            self.finish(false);
            return;
        }
        // Visibility never vetoes recovery. Once sent, a failed or lost restore
        // response is terminal; Drop must not issue the same request again.
        match self.panel.set_if(&now, base.raw, &|| true) {
            Write::NotSent => self.defer_unsent(),
            Write::Acknowledged => {
                let restored = self.read_at(base.raw).ok().as_ref() == Some(base);
                self.finish(rearm && restored);
            }
            Write::Changed | Write::Cancelled | Write::Unconfirmed => self.finish(false),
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
        // Pin the resolved login1 object and the native panel before the first edge.
        let session = if target_raw == 3123 {
            Native::active_session(None).ok()
        } else {
            None
        };
        Self(Lease::new(Native { session }, target_raw))
    }

    pub(super) fn on(&mut self, valid: &dyn Fn() -> bool) {
        self.0.on(valid);
    }
    pub(super) fn pause_readback(&mut self) -> bool {
        self.0.pause_readback()
    }
    pub(super) fn off(&mut self) {
        self.0.off();
    }
}

struct Native {
    session: Option<String>,
}

impl Native {
    fn object(path: &Path) -> Result<(u64, u64), Fault> {
        let m = fs::metadata(path).map_err(|_| Fault::Unavailable)?;
        m.is_dir().then(|| (m.dev(), m.ino())).ok_or(Fault::Changed)
    }

    fn number(path: &Path) -> Result<u32, Fault> {
        let text = fs::read_to_string(path).map_err(|_| Fault::Unavailable)?;
        let s = text.trim();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Fault::Changed);
        }
        s.parse().map_err(|_| Fault::Changed)
    }

    fn active_connector() -> Result<(u64, u64), Fault> {
        let mut one = None;
        for entry in fs::read_dir("/sys/class/drm").map_err(|_| Fault::Unavailable)? {
            let entry = entry.map_err(|_| Fault::Unavailable)?;
            let name = entry.file_name();
            let Some(card) = name
                .to_str()
                .ok_or(Fault::Changed)?
                .strip_suffix("-DSI-1")
                .and_then(|s| s.strip_prefix("card"))
            else {
                continue;
            };
            if card.is_empty() || !card.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if one.is_some() {
                return Err(Fault::Changed);
            }
            let path = entry.path();
            if fs::read_to_string(path.join("status"))
                .map_err(|_| Fault::Unavailable)?
                .trim()
                != "connected"
                || fs::read_to_string(path.join("enabled"))
                    .map_err(|_| Fault::Unavailable)?
                    .trim()
                    != "enabled"
            {
                return Err(Fault::Changed);
            }
            one = Some(Self::object(&path)?);
        }
        one.ok_or(Fault::Changed)
    }

    // Existing single, bounded, noninteractive logind transport. Reports use no child process.
    fn bus(args: &[String]) -> Command {
        let mut command = Command::new("/usr/bin/timeout");
        command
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
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    fn property(object: &str, interface: &str, property: &str) -> Result<String, Fault> {
        let args = [
            "--system",
            "get-property",
            "org.freedesktop.login1",
            object,
            interface,
            property,
        ];
        let out = Self::bus(&args.map(String::from))
            .output()
            .map_err(|_| Fault::Unavailable)?;
        if !out.status.success() {
            return Err(Fault::Unavailable);
        }
        if out.stdout.len() > 512 {
            return Err(Fault::Changed);
        }
        Ok(String::from_utf8(out.stdout)
            .map_err(|_| Fault::Changed)?
            .trim()
            .to_owned())
    }

    fn active_session(pinned: Option<&str>) -> Result<String, Fault> {
        const AUTO: &str = "/org/freedesktop/login1/session/auto";
        const SESSION: &str = "org.freedesktop.login1.Session";
        let auto = Self::property(AUTO, SESSION, "Id")?;
        let id = auto
            .strip_prefix("s \"")
            .and_then(|s| s.strip_suffix('"'))
            .ok_or(Fault::Changed)?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(Fault::Changed);
        }
        let active = Self::property(
            "/org/freedesktop/login1/seat/seat0",
            "org.freedesktop.login1.Seat",
            "ActiveSession",
        )?;
        let (active_id, object) = active
            .strip_prefix("(so) \"")
            .and_then(|s| s.strip_suffix('"'))
            .and_then(|s| s.split_once("\" \""))
            .ok_or(Fault::Changed)?;
        let name = object
            .strip_prefix("/org/freedesktop/login1/session/")
            .ok_or(Fault::Changed)?;
        if id != active_id
            || pinned.is_some_and(|old| old != object)
            || name.is_empty()
            || name == "auto"
            || name == "self"
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(Fault::Changed);
        }
        if Self::property(object, SESSION, "Active")? != "b true" {
            return Err(Fault::Changed);
        }
        // SAFETY: getuid has no preconditions; read() also excludes elevated callers.
        let uid = unsafe { libc::getuid() };
        let user = Self::property(object, SESSION, "User")?;
        let (typed_uid, user_obj) = user.split_once(" \"").ok_or(Fault::Changed)?;
        if typed_uid != format!("(uo) {uid}")
            || !user_obj.starts_with("/org/freedesktop/login1/user/")
        {
            return Err(Fault::Changed);
        }
        Ok(object.to_owned())
    }

    fn journal(message: &[u8]) -> bool {
        let Ok(socket) = UnixDatagram::unbound() else {
            return false;
        };
        socket.set_nonblocking(true).is_ok()
            && socket
                .send_to(message, "/run/systemd/journal/socket")
                .is_ok_and(|n| n == message.len())
    }

    fn raised_message(id: &PanelId) -> String {
        let (dev, ino) = id.light;
        format!(
            "MESSAGE=Odin HDR headroom raised base=1041 target=3123 max=4096 light={dev}:{ino}\n"
        )
    }
}

impl Panel for Native {
    fn read(&self, expected: Option<(&PanelId, u32)>) -> Result<Sample, Fault> {
        // SAFETY: both uid getters have no preconditions.
        if self.session.is_none()
            || unsafe { libc::getuid() == 0 || libc::getuid() != libc::geteuid() }
        {
            return Err(Fault::Changed);
        }
        // Reject each positive ownership mismatch immediately, even if a later sysfs read would fail.
        let connector = Self::active_connector()?;
        if expected.is_some_and(|(id, _)| id.connector != connector) {
            return Err(Fault::Changed);
        }
        let mut devices = fs::read_dir("/sys/class/backlight").map_err(|_| Fault::Unavailable)?;
        let entry = devices
            .next()
            .ok_or(Fault::Changed)?
            .map_err(|_| Fault::Unavailable)?;
        if entry.file_name() != std::ffi::OsStr::new(ODIN3_DSI_BACKLIGHT_DEVICE) {
            return Err(Fault::Changed);
        }
        if let Some(extra) = devices.next() {
            extra.map_err(|_| Fault::Unavailable)?;
            return Err(Fault::Changed);
        }
        let path = entry.path();
        let light = Self::object(&path)?;
        if expected.is_some_and(|(id, _)| id.light != light) {
            return Err(Fault::Changed);
        }
        let max = Self::number(&path.join("max_brightness"))?;
        if expected.is_some_and(|(id, _)| id.max != max) {
            return Err(Fault::Changed);
        }
        let raw = Self::number(&path.join("brightness"))?;
        if expected.is_some_and(|(_, r)| r != raw) {
            return Err(Fault::Changed);
        }
        let actual = Self::number(&path.join("actual_brightness"))?;
        if raw > max || actual > max || max == 0 || Self::object(&path)? != light {
            return Err(Fault::Changed);
        }
        Ok(Sample {
            id: PanelId {
                light,
                connector,
                max,
            },
            raw,
            actual,
        })
    }

    fn allows(&self, base: &Sample, target: u32) -> bool {
        (base.raw, base.actual, base.id.max, target) == (1041, 1041, 4096, 3123)
    }

    fn raised(&self, id: &PanelId) -> bool {
        Self::journal(Self::raised_message(id).as_bytes())
    }

    fn revoked(&self) {
        let _ = Self::journal(b"MESSAGE=Odin HDR headroom revoked\n");
    }

    fn set_if(&mut self, expected: &Sample, value: u32, valid: &dyn Fn() -> bool) -> Write {
        let Some(pinned) = self.session.as_deref() else {
            return Write::Changed;
        };
        let session = match Self::active_session(Some(pinned)) {
            Ok(s) => s,
            Err(Fault::Unavailable) => return Write::NotSent,
            Err(Fault::Changed) => return Write::Changed,
        };
        match self.read(Some((&expected.id, expected.raw))) {
            Err(Fault::Unavailable) => return Write::NotSent,
            Ok(now) if &now == expected => {}
            _ => return Write::Changed,
        }
        let (base, target, max) = (1041, 3123, 4096);
        if expected.id.max != max
            || !((expected.raw == base && expected.actual == base && value == target)
                || (expected.raw == target && value == base))
        {
            return Write::Changed;
        }
        let Ok(mut spec) = build_logind_set_brightness_cmd(ODIN3_DSI_BACKLIGHT_DEVICE, value)
        else {
            return Write::Changed;
        };
        let Some(object) = spec.args.get_mut(3) else {
            return Write::Changed;
        };
        if object.as_str() != "/org/freedesktop/login1/session/auto" {
            return Write::Changed;
        }
        *object = session;
        let mut cmd = Self::bus(&spec.args);
        // Last check after all property reads and command preparation. OFF supplies true.
        if !valid() {
            return Write::Cancelled;
        }
        let Ok(child) = cmd.spawn() else {
            return Write::NotSent;
        };
        // A wait error/timeout after spawn is not proof that logind didn't act.
        match child.wait_with_output() {
            Ok(out) if out.status.success() => Write::Acknowledged,
            _ => Write::Unconfirmed,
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
        // 0 = acknowledged, 1 = applied/lost reply, 2 = not applied/lost reply,
        // 3 = transient before send, 4 = confirmed identity/session change.
        mode: Rc<Cell<u8>>,
        attempts: Rc<Cell<usize>>,
        fail_notice: Rc<Cell<bool>>,
        notices: Rc<RefCell<Vec<&'static str>>>,
        withdraw_during_validation: Rc<RefCell<Option<Rc<Cell<bool>>>>>,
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
                attempts: Default::default(),
                fail_notice: Default::default(),
                notices: Default::default(),
                withdraw_during_validation: Default::default(),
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
        fn read(&self, expected: Option<(&PanelId, u32)>) -> Result<Sample, Fault> {
            let s = self.live.borrow().clone().ok_or(Fault::Unavailable)?;
            if expected.is_some_and(|(id, raw)| id != &s.id || raw != s.raw) {
                return Err(Fault::Changed);
            }
            Ok(s)
        }
        fn set_if(&mut self, expected: &Sample, value: u32, valid: &dyn Fn() -> bool) -> Write {
            self.attempts.set(self.attempts.get() + 1);
            match self.read(Some((&expected.id, expected.raw))) {
                Err(Fault::Unavailable) => return Write::NotSent,
                Err(Fault::Changed) => return Write::Changed,
                Ok(now) if &now != expected || self.mode.get() == 4 => return Write::Changed,
                Ok(_) => {}
            }
            if self.mode.get() == 3 {
                return Write::NotSent;
            }
            if let Some(edge) = self.withdraw_during_validation.borrow_mut().take() {
                edge.set(false);
            }
            if !valid() {
                return Write::Cancelled;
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
        fn raised(&self, _id: &PanelId) -> bool {
            self.notices.borrow_mut().push("raised");
            !self.fail_notice.get()
        }
        fn revoked(&self) {
            self.notices.borrow_mut().push("revoked");
        }
    }

    #[test]
    fn menu_receipt_requires_current_same_panel_readback() {
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        l.on(&|| true);
        assert!(l.pause_readback());
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
        l.on(&|| true);
        f.raw(1900);
        assert!(l.pause_readback());
        l.on(&|| true);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041, 3123]);
        f.live.borrow_mut().as_mut().unwrap().actual = 1800;
        assert!(!l.pause_readback());
        f.raw(1800);
        f.live.borrow_mut().as_mut().unwrap().id.connector.1 += 1;
        assert!(!l.pause_readback());
        *f.live.borrow_mut() = None;
        assert!(!l.pause_readback());
    }

    #[test]
    fn w53_pause_readback_accepts_disabled_baseline_after_retired_rollback_but_rejects_deferred() {
        // Return::Retire from on() Fault::Unavailable: pause_readback rolls back to
        // baseline, transitions to Disabled, returns true, and never rearms on().
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        l.on(&|| true);
        let saved = f.live.borrow_mut().take();
        l.on(&|| true);
        assert!(l.state == State::Raised(Return::Retire));
        *f.live.borrow_mut() = saved;
        assert!(l.pause_readback());
        assert!(l.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
        assert_eq!(&*f.notices.borrow(), &["raised", "revoked"]);
        l.on(&|| true);
        assert!(l.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
        assert!(l.pause_readback());
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);

        // Return::Retire from on() actual!=target immediately rolls back to Disabled:
        // subsequent pause_readback still accepts the fresh baseline without rearming.
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        l.on(&|| true);
        f.live.borrow_mut().as_mut().unwrap().actual = 2900;
        l.on(&|| true);
        assert!(l.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
        assert_eq!(&*f.notices.borrow(), &["raised", "revoked"]);
        assert!(l.pause_readback());
        l.on(&|| true);
        assert!(l.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);

        // Return::Last from first off() hitting Fault::Unavailable or Write::NotSent:
        // pause_readback retries restore to baseline -> Disabled, returns true, no rearm.
        for read_error in [true, false] {
            let f = Fake::new();
            let mut l = Lease::new(f.clone(), 3123);
            l.on(&|| true);
            let saved = f.live.borrow().clone();
            if read_error {
                *f.live.borrow_mut() = None;
            } else {
                f.mode.set(3);
            }
            l.off();
            assert!(l.state == State::Raised(Return::Last));
            assert_eq!(&*f.notices.borrow(), &["raised"]);
            *f.live.borrow_mut() = saved;
            f.mode.set(0);
            assert!(l.pause_readback());
            assert!(l.state == State::Disabled);
            assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
            assert_eq!(&*f.notices.borrow(), &["raised", "revoked"]);
            l.on(&|| true);
            assert!(l.state == State::Disabled);
            assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
        }

        // ReturnOnly rollback (e.g. failed raise notice) -> Disabled at baseline:
        // pause_readback returns true while keeping the lease permanently disabled.
        let f = Fake::new();
        f.fail_notice.set(true);
        let mut l = Lease::new(f.clone(), 3123);
        l.on(&|| true);
        assert!(l.state == State::Disabled);
        f.fail_notice.set(false);
        assert!(l.pause_readback());
        l.on(&|| true);
        assert!(l.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
        assert_eq!(&*f.notices.borrow(), &["raised"]);

        // Deferred rollback during pause_readback (Write::NotSent -> Return::Last)
        // must still return false until the single retry restores baseline.
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        l.on(&|| true);
        f.mode.set(3);
        assert!(!l.pause_readback());
        assert!(l.state == State::Raised(Return::Last));
        assert_eq!(&*f.writes.borrow(), &[3123]);
        assert_eq!(&*f.notices.borrow(), &["raised"]);
        f.mode.set(0);
        assert!(l.pause_readback());
        assert!(l.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);
        assert_eq!(&*f.notices.borrow(), &["raised", "revoked"]);
        l.on(&|| true);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041]);

        // Unresolved ReturnOnly(true): rejects when retry is unsent and panel stays at target;
        // accepts once retry restores baseline and stays Disabled.
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        f.raw(3123);
        l.state = State::ReturnOnly(true);
        f.mode.set(3);
        assert!(!l.pause_readback());
        assert!(l.state == State::Disabled);
        assert!(f.writes.borrow().is_empty());

        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        f.raw(3123);
        l.state = State::ReturnOnly(true);
        assert!(l.pause_readback());
        assert!(l.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[1041]);
        l.on(&|| true);
        assert_eq!(&*f.writes.borrow(), &[1041]);

        // Even if the follow-up panel.read(None) observes &now == base, pending
        // State::Raised(Return::Last) and State::ReturnOnly(true) must return false.
        struct DeferOnTargetRead {
            base: Sample,
        }
        impl Panel for DeferOnTargetRead {
            fn read(&self, expected: Option<(&PanelId, u32)>) -> Result<Sample, Fault> {
                if expected.is_some() {
                    Err(Fault::Unavailable)
                } else {
                    Ok(self.base.clone())
                }
            }
            fn set_if(&mut self, _: &Sample, _: u32, _: &dyn Fn() -> bool) -> Write {
                unreachable!("deferred target read must not dispatch")
            }
            fn raised(&self, _: &PanelId) -> bool {
                true
            }
            fn revoked(&self) {}
        }
        let base = Fake::new().read(None).unwrap();
        for (initial, deferred) in [
            (State::Raised(Return::Normal), State::Raised(Return::Last)),
            (State::Raised(Return::Retire), State::Raised(Return::Last)),
            (State::ReturnOnly(false), State::ReturnOnly(true)),
        ] {
            let mut l = Lease::new(DeferOnTargetRead { base: base.clone() }, 3123);
            l.state = initial;
            assert!(!l.pause_readback());
            assert!(l.state == deferred);
        }

        // Disabled lease without an admitted baseline must still reject pause_readback.
        let f = Fake::new();
        *f.live.borrow_mut() = None;
        let mut l = Lease::new(f.clone(), 3123);
        *f.live.borrow_mut() = Some(base);
        assert!(l.state == State::Disabled);
        assert!(!l.pause_readback());
    }

    #[test]
    fn verified_edges_are_idempotent_and_drop_restores() {
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 3123);
        l.off();
        l.on(&|| true);
        l.on(&|| true);
        l.off();
        l.off();
        l.on(&|| true);
        drop(l);
        assert_eq!(&*f.writes.borrow(), &[3123, 1041, 3123, 1041]);
    }
    #[test]
    fn user_and_device_takeover_never_rearm_or_restore() {
        for replace in [false, true] {
            let f = Fake::new();
            let mut l = Lease::new(f.clone(), 2400);
            l.on(&|| true);
            if replace {
                f.live.borrow_mut().as_mut().unwrap().id.light.1 += 1;
            } else {
                f.raw(1900);
            }
            l.off();
            l.on(&|| true);
            drop(l);
            assert_eq!(&*f.writes.borrow(), &[2400]);
        }
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 2300);
        l.on(&|| true);
        l.off();
        f.raw(1200);
        l.on(&|| true);
        drop(l);
        assert_eq!(&*f.writes.borrow(), &[2300, 1041]);
    }
    #[test]
    fn refuses_zero_over_budget_inactive_or_unacknowledged_writes() {
        for target in [0, 900, 3124, 4096] {
            let f = Fake::new();
            Lease::new(f.clone(), target).on(&|| true);
            assert!(f.writes.borrow().is_empty());
        }
        let f = Fake::new();
        f.mode.set(3);
        Lease::new(f.clone(), 2200).on(&|| true);
        assert!(f.writes.borrow().is_empty());
        *f.live.borrow_mut() = None;
        Lease::new(f.clone(), 2200).on(&|| true);
        assert!(f.writes.borrow().is_empty());
    }
    #[test]
    fn lost_reply_rolls_back_only_if_target_really_changed() {
        for (mode, expected) in [(1, vec![2090, 1041]), (2, vec![2090])] {
            let f = Fake::new();
            f.mode.set(mode);
            let mut l = Lease::new(f.clone(), 2090);
            l.on(&|| true);
            l.on(&|| true);
            l.off();
            drop(l);
            assert_eq!(*f.writes.borrow(), expected);
        }
    }

    #[test]
    fn first_on_cannot_adopt_a_changed_or_initially_missing_panel() {
        for change_identity in [false, true] {
            let f = Fake::new();
            let mut l = Lease::new(f.clone(), 2400);
            if change_identity {
                f.live.borrow_mut().as_mut().unwrap().id.light.1 += 1;
            } else {
                f.raw(1100);
            }
            l.on(&|| true);
            f.raw(1041);
            l.on(&|| true);
            assert!(f.writes.borrow().is_empty());
        }
        let f = Fake::new();
        let original = f.live.borrow_mut().take();
        let mut l = Lease::new(f.clone(), 3123);
        *f.live.borrow_mut() = original;
        l.on(&|| true);
        assert!(f.writes.borrow().is_empty());
    }

    #[test]
    fn native_admission_and_receipt_require_the_experimental_tuple() {
        let n = Native { session: None };
        let mut s = Fake::new().read(None).unwrap();
        for (raw, actual, max, target, allowed) in [
            (1041, 1041, 4095, 3123, false),
            (1042, 1042, 4096, 3123, false),
            (1041, 1040, 4096, 3123, false),
            (1041, 1041, 4096, 3100, false),
            (1041, 1041, 4096, 3123, true),
        ] {
            s.raw = raw;
            s.actual = actual;
            s.id.max = max;
            assert_eq!(n.allows(&s, target), allowed);
        }
        s.id.light = (259, 10001);
        assert_eq!(
            Native::raised_message(&s.id),
            "MESSAGE=Odin HDR headroom raised base=1041 target=3123 max=4096 light=259:10001\n"
        );
    }

    #[test]
    fn cancelled_after_validation_never_dispatches_and_cannot_veto_return() {
        let f = Fake::new();
        let mut l = Lease::new(f.clone(), 2400);
        let edge = Rc::new(Cell::new(true));
        *f.withdraw_during_validation.borrow_mut() = Some(edge.clone());
        l.on(&|| edge.get());
        assert!(f.writes.borrow().is_empty());
        assert!(f.notices.borrow().is_empty());
        edge.set(true);
        l.on(&|| edge.get());
        edge.set(false);
        l.off();
        assert_eq!(*f.writes.borrow(), [2400, 1041]);
        assert_eq!(*f.notices.borrow(), ["raised", "revoked"]);
    }

    #[test]
    fn one_independent_off_or_drop_retries_a_provably_unsent_restore() {
        for read_error in [true, false] {
            for use_drop in [true, false] {
                let f = Fake::new();
                let mut l = Lease::new(f.clone(), 2400);
                l.on(&|| true);
                let old = f.live.borrow().clone();
                if read_error {
                    *f.live.borrow_mut() = None;
                } else {
                    f.mode.set(3);
                }
                l.off();
                assert_eq!(*f.notices.borrow(), ["raised"]);
                *f.live.borrow_mut() = old;
                f.mode.set(0);
                l.on(&|| true);
                if !use_drop {
                    l.off();
                    l.on(&|| true);
                }
                drop(l);
                assert_eq!(*f.writes.borrow(), [2400, 1041]);
                assert_eq!(*f.notices.borrow(), ["raised", "revoked"]);
            }
        }
    }

    #[test]
    fn no_third_attempt_no_retry_after_dispatch_or_confirmed_session_change() {
        for mode in [1, 2, 3, 4] {
            let f = Fake::new();
            let mut l = Lease::new(f.clone(), 2400);
            l.on(&|| true);
            f.mode.set(mode);
            l.off();
            if mode == 3 {
                l.off();
            }
            let attempts = f.attempts.get();
            assert_eq!(attempts, if mode == 3 { 3 } else { 2 });
            f.mode.set(0);
            l.off();
            l.on(&|| true);
            drop(l);
            assert_eq!(f.attempts.get(), attempts);
            assert_eq!(*f.notices.borrow(), ["raised", "revoked"]);
            if mode == 1 || mode == 2 {
                assert_eq!(*f.writes.borrow(), [2400, 1041]);
            } else {
                assert_eq!(*f.writes.borrow(), [2400]);
            }
        }
    }

    #[test]
    fn failed_raise_notice_rolls_back_without_rearming_or_false_notices() {
        let f = Fake::new();
        f.fail_notice.set(true);
        let mut l = Lease::new(f.clone(), 2400);
        l.on(&|| true);
        assert_eq!(*f.writes.borrow(), [2400, 1041]);
        f.fail_notice.set(false);
        l.on(&|| true);
        l.off();
        drop(l);
        assert_eq!(*f.notices.borrow(), ["raised"]); // one failed send; never published Raised
        assert_eq!(*f.writes.borrow(), [2400, 1041]);
        for mode in [1, 2, 3, 4] {
            let f = Fake::new();
            f.mode.set(mode);
            let mut l = Lease::new(f.clone(), 2400);
            l.on(&|| true);
            l.off();
            drop(l);
            assert!(f.notices.borrow().is_empty());
        }
    }

    // Simulate an acknowledged request whose next observation is stale or absent.
    // The in-memory panel owns the actual state; this wrapper only delays reads.
    #[derive(Clone, Copy)]
    enum PostRaiseObservation {
        StaleActual(u32),
        Unavailable(usize),
    }

    struct DelayedReadback {
        panel: Fake,
        after_raise: PostRaiseObservation,
        pending_observation: Cell<Option<PostRaiseObservation>>,
    }

    impl DelayedReadback {
        fn new(panel: Fake, after_raise: PostRaiseObservation) -> Self {
            Self {
                panel,
                after_raise,
                pending_observation: Cell::new(None),
            }
        }
    }

    impl Panel for DelayedReadback {
        fn read(&self, expected: Option<(&PanelId, u32)>) -> Result<Sample, Fault> {
            let mut sample = self.panel.read(expected)?;
            if expected.is_some() {
                match self.pending_observation.take() {
                    Some(PostRaiseObservation::StaleActual(raw)) => sample.actual = raw,
                    Some(PostRaiseObservation::Unavailable(reads)) => {
                        if reads > 1 {
                            self.pending_observation
                                .set(Some(PostRaiseObservation::Unavailable(reads - 1)));
                        }
                        return Err(Fault::Unavailable);
                    }
                    None => {}
                }
            }
            Ok(sample)
        }

        fn set_if(&mut self, expected: &Sample, value: u32, valid: &dyn Fn() -> bool) -> Write {
            let outcome = self.panel.set_if(expected, value, valid);
            if value > expected.raw && matches!(outcome, Write::Acknowledged) {
                self.pending_observation.set(Some(self.after_raise));
            }
            outcome
        }

        fn raised(&self, id: &PanelId) -> bool {
            self.panel.raised(id)
        }

        fn revoked(&self) {
            self.panel.revoked();
        }
    }

    #[test]
    fn m49l_stale_actual_after_ack_never_publishes_raise() {
        let f = Fake::new();
        let mut lease = Lease::new(
            DelayedReadback::new(f.clone(), PostRaiseObservation::StaleActual(1041)),
            2400,
        );
        lease.on(&|| true);
        assert!(f.notices.borrow().is_empty(), "an acknowledged request is not fresh actual brightness");
        assert!(lease.state == State::Disabled);
        assert_eq!(&*f.writes.borrow(), &[2400, 1041]);
        assert_eq!(f.read(None).unwrap().actual, 1041);
        assert!(lease.pause_readback());
        lease.on(&|| true);
        drop(lease);
        assert_eq!(f.attempts.get(), 2);
        assert_eq!(&*f.writes.borrow(), &[2400, 1041]);
        assert!(f.notices.borrow().is_empty());
    }

    #[test]
    fn m49l_missing_readback_retires_raise_but_preserves_one_conditional_return() {
        let f = Fake::new();
        let mut lease = Lease::new(
            DelayedReadback::new(f.clone(), PostRaiseObservation::Unavailable(2)),
            2400,
        );
        lease.on(&|| true);
        assert!(lease.state == State::ReturnOnly(true), "first rollback read sent nothing");
        assert_eq!(&*f.writes.borrow(), &[2400]);
        assert_eq!(f.attempts.get(), 1);
        assert!(f.notices.borrow().is_empty());

        // A later ON must not reinterpret the now-readable target as a proven
        // raise. The independent pause may prove the baseline after rollback.
        lease.on(&|| true);
        assert!(lease.state == State::ReturnOnly(true));
        assert_eq!(&*f.writes.borrow(), &[2400]);
        assert!(f.notices.borrow().is_empty());
        assert!(lease.pause_readback());
        assert!(lease.state == State::Disabled);
        assert_eq!(f.read(None).unwrap().actual, 1041);
        lease.off();
        lease.on(&|| true);
        drop(lease);
        assert_eq!(f.attempts.get(), 2);
        assert_eq!(&*f.writes.borrow(), &[2400, 1041]);
        assert!(f.notices.borrow().is_empty());
    }
}
