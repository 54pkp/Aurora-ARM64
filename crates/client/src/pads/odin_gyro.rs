//! Read-only evidence for the Odin 3 managed Deck target without a native
//! SDL gamepad handle. Never a controller, calibration ticket or output lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OdinGyroStatus {
    /// A managed route was identified but could not be verified or read.
    Unavailable,
    /// Bound and readable, waiting for distinct gyro data.
    Waiting,
    /// Recent consecutive reports contained changing gyro fields.
    Reporting,
}

/// Request status from the existing UI reader only. No I/O on the caller,
/// no reader startup and no data collection for a passive launcher alone.
/// Refresh while the status is visible. Demand expires after 500 ms.
pub fn odin_gyro_status() -> Option<OdinGyroStatus> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return managed::status();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    None
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod evidence {
    use super::OdinGyroStatus;
    use crate::pads::GYRO_REPORT_MAX_AGE;
    use std::time::Instant;

    // InputPlumber v0.83.0 drivers/steam_deck/hid_report.rs and
    // input/target/steam_deck.rs:poll(). The counter is incremented by
    // the transport, independently of IMU delivery. It is NOT a clock.
    #[derive(Default)]
    pub(super) struct Reports {
        drained: Option<Instant>,
        previous: Option<(u32, [i16; 3])>,
        changed: Option<Instant>,
    }

    impl Reports {
        // Caller retires the entire reader on any protocol, I/O or backlog failure.
        pub(super) fn drain(
            &mut self,
            input: &mut impl std::io::Read,
            start: Instant,
        ) -> Option<(OdinGyroStatus, Instant)> {
            use std::io::ErrorKind;
            // The previous complete drain bounds the age conservatively.
            // Drop the initial queue and any backlog after a scheduling stall.
            let since = self.drained.filter(|at| {
                start
                    .checked_duration_since(*at)
                    .is_some_and(|age| age < GYRO_REPORT_MAX_AGE)
            });
            if since.is_none() {
                *self = Self::default();
            }
            // hidraw delivers indivisible reports. Inspect only the framing
            // and signed gyro triple, never parse controls or retain packets.
            let mut bytes = [0; 65];
            for _ in 0..128 {
                match input.read(&mut bytes) {
                    Ok(64) if bytes[..4] == [1, 0, 9, 64] => {
                        if let Some(at) = since
                            && !self.accept(&bytes[..64], at)
                        {
                            return None;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        self.drained = Some(start);
                        return Some(self.status(start));
                    }
                    _ => return None,
                }
            }
            None
        }

        pub(super) fn accept(&mut self, bytes: &[u8], since: Instant) -> bool {
            if bytes.len() != 64 || bytes[..4] != [1, 0, 9, 64] {
                *self = Self::default();
                return false;
            }
            let seq = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            let axes = [30usize, 32, 34].map(|i| i16::from_le_bytes([bytes[i], bytes[i + 1]]));
            if let Some((last, prior)) = self.previous.replace((seq, axes)) {
                if last.wrapping_add(1) != seq {
                    *self = Self::default();
                    return false;
                }
                // Do not treat a device reset to neutral or a constant
                // placeholder report as proof of ongoing motion input.
                if axes != prior && axes != [0; 3] && prior != [0; 3] {
                    self.changed = Some(since);
                }
            }
            true
        }

        pub(super) fn status(&self, now: Instant) -> (OdinGyroStatus, Instant) {
            if let Some(at) = self.changed
                && now
                    .checked_duration_since(at)
                    .is_some_and(|age| age < GYRO_REPORT_MAX_AGE)
            {
                return (OdinGyroStatus::Reporting, at);
            }
            (OdinGyroStatus::Waiting, now)
        }
    }

    pub(super) fn matched_sources(paths: &str, pads: &str, buttons: &str) -> bool {
        let mut fields = paths.split_ascii_whitespace();
        if fields.next() != Some("as") || fields.next() != Some("3") {
            return false;
        }
        let Some(mut paths) = fields
            .map(|p| p.strip_prefix('"')?.strip_suffix('"'))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let mut expected = [pads, buttons, "/dev/fastrpc-adsp-secure"];
        expected.sort_unstable();
        paths.sort_unstable();
        paths == expected && pads != buttons
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod managed {
    use super::{
        OdinGyroStatus,
        evidence::{Reports, matched_sources},
    };
    use crate::pads::{
        GYRO_REPORT_MAX_AGE,
        deck_uhid_identity::{DeckHidraw, DeckTarget, deck_target_with, numbered},
        platform::{inputplumber_read, named_platform_event, probe_deck_hidraw},
    };
    use std::{
        fs::{self, File},
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        path::Path,
        sync::{Mutex, mpsc},
        time::{Duration, Instant},
    };

    const RECHECK: Duration = Duration::from_millis(900);
    const LEASE: Duration = Duration::from_millis(1800);
    static DEMAND: Mutex<Option<Instant>> = Mutex::new(None);
    static OBSERVED: Mutex<Option<(OdinGyroStatus, Instant)>> = Mutex::new(None);

    pub(super) fn status() -> Option<OdinGyroStatus> {
        *DEMAND.try_lock().ok()? = Some(Instant::now());
        let (value, expires) = (*OBSERVED.try_lock().ok()?)?;
        (Instant::now() < expires).then_some(value)
    }

    fn publish(value: Option<(OdinGyroStatus, Instant)>) {
        if let Ok(mut observed) = OBSERVED.lock() {
            *observed = value;
        }
    }

    fn unique_raw() -> Option<DeckHidraw> {
        let mut found = None;
        for entry in fs::read_dir("/sys/devices/virtual/misc/uhid").ok()? {
            let entry = entry.ok()?;
            if !crate::pads::deck_uhid_identity::deck_uhid_parent_name(entry.file_name().to_str()?)
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            let first = fs::read_dir(entry.path().join("hidraw"))
                .ok()?
                .next()?
                .ok()?;
            if !numbered(first.file_name().to_str()?, "hidraw") {
                return None;
            }
            found = Some(probe_deck_hidraw(
                &Path::new("/dev").join(first.file_name()),
            )?);
        }
        found
    }

    fn prove(target: DeckTarget) -> Option<(DeckHidraw, DeckTarget)> {
        let raw = unique_raw()?;
        let property = |key| {
            inputplumber_read(&[
                "get-property",
                &target.owner,
                "/org/shadowblip/InputPlumber/CompositeDevice0",
                "org.shadowblip.Input.CompositeDevice",
                key,
            ])
        };
        let node = |name| {
            named_platform_event(Path::new("/sys/class/input"), Path::new("/dev/input"), name)
        };
        let buttons = node("gpio-keys-paddles")?.0;
        let pad = node("AYN Odin3 Gamepad")?.0;
        let paths = property("SourceDevicePaths")?;
        if !matched_sources(&paths, pad.to_str()?, buttons.to_str()?)
            || !property("Capabilities")?
                .split_ascii_whitespace()
                .any(|p| p == "\"Gyroscope:Center\"")
            || property("SourceDevicePaths")?.trim() != paths.trim()
            || inputplumber_read(&[
                "call",
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                "s",
                "org.shadowblip.InputPlumber",
            ])?
            .trim()
                != format!("s \"{}\"", target.owner)
            || unique_raw()? != raw
        {
            return None;
        }
        Some((raw, target))
    }

    struct Reader {
        raw: DeckHidraw,
        target: DeckTarget,
        file: File,
        proven: Instant,
        reports: Reports,
    }

    impl Reader {
        fn open(raw: DeckHidraw, target: DeckTarget, proven: Instant) -> Option<Self> {
            if proven.elapsed() >= LEASE || probe_deck_hidraw(&raw.device)? != raw {
                return None;
            }
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(&raw.device)
                .ok()?;
            let meta = file.metadata().ok()?;
            if !meta.file_type().is_char_device()
                || (meta.dev(), meta.ino(), meta.rdev()) != raw.node_key
                || probe_deck_hidraw(&raw.device)? != raw
            {
                return None;
            }
            Some(Self {
                raw,
                target,
                file,
                proven,
                reports: Reports::default(),
            })
        }

        fn current(&self) -> bool {
            use std::os::unix::ffi::OsStrExt;
            let Ok(path) = std::ffi::CString::new(self.raw.device.as_os_str().as_bytes()) else {
                return false;
            };
            // SAFETY: path is NUL-terminated, borrowed only for this call.
            if unsafe {
                libc::faccessat(
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    libc::R_OK,
                    libc::AT_EACCESS | libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                return false;
            }
            let Ok(meta) = fs::symlink_metadata(&self.raw.device) else {
                return false;
            };
            meta.file_type().is_char_device()
                && (meta.dev(), meta.ino(), meta.rdev()) == self.raw.node_key
                && self.proven.elapsed() < LEASE
        }

        fn sample(&mut self) -> Option<(OdinGyroStatus, Instant)> {
            if !self.current() {
                return None;
            }
            let (value, at) = self.reports.drain(&mut self.file, Instant::now())?;
            // Bound the displayed receipt by both the sample age and the
            // original owner lease, including when the reader stalls.
            self.current()
                .then_some((value, (at + GYRO_REPORT_MAX_AGE).min(self.proven + LEASE)))
        }
    }

    enum Proof {
        Absent,
        Failed,
        Verified(DeckHidraw, DeckTarget),
    }

    #[derive(Default)]
    pub(crate) struct Monitor {
        checked: Option<Instant>,
        pending: Option<mpsc::Receiver<Proof>>,
        identified: bool,
        reader: Option<Reader>,
    }

    impl Monitor {
        pub(crate) fn tick(&mut self, enabled: bool) {
            if !enabled
                || !DEMAND
                    .lock()
                    .is_ok_and(|d| d.is_some_and(|t| t.elapsed() < Duration::from_millis(500)))
                || std::env::var_os("AURORA_ODIN_SESSION").as_deref()
                    != Some(std::ffi::OsStr::new("1"))
            {
                self.reset();
                return;
            }
            if let Some(rx) = &self.pending {
                match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {}
                    result => {
                        self.pending = None;
                        self.reader = match (result, self.checked) {
                            (Ok(Proof::Verified(raw, target)), Some(at))
                                if at.elapsed() < LEASE =>
                            {
                                self.identified = true;
                                if let Some(mut reader) = self.reader.take()
                                    && reader.raw == raw
                                    && reader.target == target
                                    && reader.current()
                                {
                                    reader.proven = at;
                                    Some(reader)
                                } else {
                                    Reader::open(raw, target, at)
                                }
                            }
                            (Ok(Proof::Absent), _) => {
                                self.identified = false;
                                None
                            }
                            _ => {
                                self.identified = true;
                                None
                            }
                        };
                    }
                }
            }
            if self.pending.is_none() && self.checked.is_none_or(|t| t.elapsed() >= RECHECK) {
                self.checked = Some(Instant::now());
                let (tx, rx) = mpsc::channel();
                if std::thread::Builder::new()
                    .name("odin-gyro-proof".into())
                    .spawn(move || {
                        let proof = match deck_target_with(inputplumber_read) {
                            Some(target) => prove(target).map_or(Proof::Failed, |(raw, target)| {
                                Proof::Verified(raw, target)
                            }),
                            None => Proof::Absent,
                        };
                        let _ = tx.send(proof);
                    })
                    .is_ok()
                {
                    self.pending = Some(rx);
                } else {
                    self.reader = None;
                }
            }
            let observation = self.reader.as_mut().and_then(Reader::sample);
            if observation.is_none() {
                self.reader = None;
            }
            publish(observation.or_else(|| {
                self.identified.then(|| {
                    (
                        OdinGyroStatus::Unavailable,
                        Instant::now() + GYRO_REPORT_MAX_AGE,
                    )
                })
            }));
        }

        pub(crate) fn reset(&mut self) {
            if self.checked.is_none() {
                return;
            }
            self.identified = false;
            self.reader = None;
            self.pending = None;
            self.checked = None;
            publish(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OdinGyroStatus::*,
        evidence::{Reports, matched_sources},
    };
    use crate::pads::GYRO_REPORT_MAX_AGE;
    use std::time::{Duration, Instant};

    fn frame(seq: u32, axes: [i16; 3]) -> [u8; 64] {
        let mut b = [0; 64];
        b[..4].copy_from_slice(&[1, 0, 9, 64]);
        b[4..8].copy_from_slice(&seq.to_le_bytes());
        for (i, v) in axes.iter().enumerate() {
            b[30 + 2 * i..32 + 2 * i].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    #[test]
    fn w52_odin_gyro_initial_queue_stalls_and_failed_drains_never_qualify() {
        struct Feed(u32, std::io::ErrorKind);
        impl std::io::Read for Feed {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    return Err(self.1.into());
                }
                self.0 -= 1;
                out[..64].copy_from_slice(&frame(500 - self.0, [1, self.0 as i16, 0]));
                Ok(64)
            }
        }
        let batch = || Feed(2, std::io::ErrorKind::WouldBlock);
        let mut r = Reports::default();
        let now = Instant::now();
        assert_eq!(r.drain(&mut batch(), now).unwrap().0, Waiting);
        assert_eq!(r.drain(&mut batch(), now).unwrap().0, Reporting);
        let stalled = now + GYRO_REPORT_MAX_AGE;
        assert_eq!(r.drain(&mut batch(), stalled).unwrap().0, Waiting);
        assert!(
            r.drain(&mut Feed(0, std::io::ErrorKind::PermissionDenied), stalled)
                .is_none()
        );
        assert!(
            Reports::default()
                .drain(&mut Feed(128, std::io::ErrorKind::WouldBlock), now)
                .is_none()
        );
    }

    #[test]
    fn w52_odin_gyro_changes_require_axes_not_transport_or_controls() {
        let mut r = Reports::default();
        let now = Instant::now();
        let mut bytes = frame(1, [0; 3]);
        assert!(r.accept(&bytes, now));
        for i in 2..=8 {
            bytes = frame(i, [0; 3]);
            bytes[8..30].fill(i as u8);
            bytes[36..].fill(i as u8);
            assert!(r.accept(&bytes, now));
        }
        assert_eq!(r.status(now).0, Waiting);
        assert!(r.accept(&frame(9, [1, 0, 0]), now));
        assert!(r.accept(&frame(10, [1, 0, 0]), now));
        assert_eq!(r.status(now).0, Waiting);
        assert!(r.accept(&frame(11, [1, 0, -1]), now));
        assert_eq!(r.status(now).0, Reporting);
        let later = now + GYRO_REPORT_MAX_AGE - Duration::from_millis(1);
        assert!(r.accept(&frame(12, [1, 0, -1]), later));
        assert_eq!(r.status(later), (Reporting, now));
        assert_eq!(r.status(now + GYRO_REPORT_MAX_AGE).0, Waiting);
        assert!(r.accept(&frame(13, [0; 3]), later));
        assert_eq!(r.status(now + GYRO_REPORT_MAX_AGE).0, Waiting);
    }

    #[test]
    fn w52_odin_gyro_wrap_replay_gap_and_shape_fences() {
        let now = Instant::now();
        for bad in [0, 2, u32::MAX] {
            let mut r = Reports::default();
            assert!(r.accept(&frame(u32::MAX, [0, 1, 0]), now));
            assert!(r.accept(&frame(0, [0, -1, 0]), now));
            assert_eq!(r.status(now).0, Reporting);
            assert!(!r.accept(&frame(bad, [1; 3]), now));
            assert_eq!(r.status(now).0, Waiting);
            assert!(r.accept(&frame(1, [1; 3]), now));
            assert_eq!(r.status(now).0, Waiting);
        }
        let mut r = Reports::default();
        let mut bytes = frame(1, [1; 3]);
        assert!(!r.accept(&bytes[..63], now));
        assert!(!r.accept(&[0; 65], now));
        for index in 0..4 {
            bytes[index] ^= 1;
            assert!(!r.accept(&bytes, now));
            bytes[index] ^= 1;
        }
    }

    #[test]
    fn w52_odin_gyro_sources_reject_virtual_xbox_and_malformed_inventory() {
        let ok = r#"as 3 "/dev/input/event3" "/dev/fastrpc-adsp-secure" "/dev/input/event5""#;
        let matches = |s: &str| matched_sources(s, "/dev/input/event5", "/dev/input/event3");
        assert!(matches(ok));
        assert!(!matches(&ok.replace("event5", "event12")));
        assert!(!matches(&ok.replace("event3", "event5")));
        assert!(!matches(&ok.replace("adsp", "cdsp")));
        assert!(!matches(&ok.replace("as 3", "as 4")));
        assert!(!matches(&format!("{ok} unquoted")));
    }
}
