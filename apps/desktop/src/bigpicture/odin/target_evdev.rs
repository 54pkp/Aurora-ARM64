//! Optional read-only shadow of one InputPlumber virtual gamepad output.
//! Never open an InputPlumber source, remap buttons, or claim the input device.
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io,
    mem::{MaybeUninit, size_of, size_of_val},
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{Interest, unix::AsyncFd},
    time::{Instant, sleep_until},
};

const EV_KEY: u16 = 1;
const EV_SYN: u16 = 0;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
// Linux UAPI names the same EV_KEY code BTN_X (Xbox) and BTN_NORTH
// (position label used by Nintendo layouts). 0x134 is BTN_Y/BTN_WEST,
// *not* a second X. Keep raw reads limited to the verified virtual target.
const BTN_NORTH: u16 = 0x133;
pub(super) const BTN_X: u16 = BTN_NORTH;
const BTN_SOUTH: u16 = 0x130;
const BTN_TR: u16 = 0x137;
const IOC_EVDEV: u32 = b'E' as u32;
const WORD_BITS: usize = libc::c_ulong::BITS as usize;
// Also retire an idle fd if virtual-device teardown does not wake the reader.
// Edges and snapshots are checked regardless of this timer.
const BINDING_RECHECK: Duration = Duration::from_millis(250);
type KeyMap = [libc::c_ulong; 0x300 / WORD_BITS];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TargetKind {
    Xb360,
    XboxSeries,
    DeckUhid,
}

impl TargetKind {
    pub(super) fn from_dbus_type(kind: &str) -> Option<Self> {
        Some(match kind {
            "xb360" => Self::Xb360,
            "xbox-series" => Self::XboxSeries,
            "deck-uhid" => Self::DeckUhid,
            // Stock hid-playstation reports DualSense Square as BTN_WEST
            // and Triangle as BTN_NORTH. Do not infer X from 0x133 there;
            // a lone DS5 remains on dbus0, with no alternative key read.
            _ => return None,
        })
    }

    fn matches(self, input: &Path, id: [u16; 4], name: &str, phys: &str) -> bool {
        if phys.starts_with("aurora-vpad/") {
            return false;
        }
        match self {
            Self::Xb360 => {
                input.starts_with("/sys/devices/virtual/input")
                    && id == [3, 0x045e, 0x028e, 1]
                    && name == "Microsoft X-Box 360 pad"
                    && phys.is_empty()
            }
            Self::XboxSeries => {
                input.starts_with("/sys/devices/virtual/input")
                    && id == [3, 0x045e, 0x0b12, 1]
                    && name == "Microsoft Xbox Series S|X Controller"
                    && phys.is_empty()
            }
            Self::DeckUhid => {
                input.starts_with("/sys/devices/virtual/misc/uhid")
                    && matches!(id, [3, 0x28de, 0x12f0 | 0x1205, _])
                    && matches!(
                        name,
                        "Generic Steam Controller" | "Steam Controller" | "Steam Deck"
                    )
            }
        }
    }
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn sysfs_has_key(bitmap: &str, code: u16) -> bool {
    let bit = usize::from(code);
    bitmap
        .split_ascii_whitespace()
        .rev()
        .nth(bit / WORD_BITS)
        .and_then(|word| libc::c_ulong::from_str_radix(word, 16).ok())
        .is_some_and(|word| word & (1 << (bit % WORD_BITS)) != 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
}

impl From<&fs::Metadata> for FileIdentity {
    fn from(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
}

fn char_node_identity(meta: &fs::Metadata, rdev: u64) -> Option<FileIdentity> {
    (meta.file_type().is_char_device() && meta.rdev() == rdev).then(|| meta.into())
}

fn named_node_identity(path: &Path, rdev: u64) -> Option<FileIdentity> {
    // Do not follow a replacement symlink.
    char_node_identity(&fs::symlink_metadata(path).ok()?, rdev)
}

struct Candidate {
    class: PathBuf,
    event: PathBuf,
    sysfs: FileIdentity,
    rdev: u64,
}

impl Candidate {
    fn inspect(kind: TargetKind, class: &Path) -> Option<Self> {
        let event_name = class.file_name()?.to_str()?;
        if !numbered(event_name, "event") {
            return None;
        }
        let event = fs::canonicalize(class).ok()?;
        let input = event.parent()?;
        if event.file_name()?.to_str()? != event_name
            || !numbered(input.file_name()?.to_str()?, "input")
            || !(input.starts_with("/sys/devices/virtual/input")
                || input.starts_with("/sys/devices/virtual/misc/uhid"))
        {
            return None;
        }
        let hex =
            |key| u16::from_str_radix(fs::read_to_string(input.join(key)).ok()?.trim(), 16).ok();
        let id = [
            hex("id/bustype")?,
            hex("id/vendor")?,
            hex("id/product")?,
            hex("id/version")?,
        ];
        let name = fs::read_to_string(input.join("name")).ok()?;
        let phys = fs::read_to_string(input.join("phys")).ok()?;
        let keys = fs::read_to_string(input.join("capabilities/key")).ok()?;
        if !kind.matches(input, id, name.trim(), phys.trim())
            || !sysfs_has_key(&keys, BTN_X)
            || !sysfs_has_key(&keys, BTN_SOUTH)
        {
            return None;
        }
        // Bind the class/event path to the expected character-device number
        // before any open; re-check its generation on the opened descriptor.
        let numbers = fs::read_to_string(event.join("dev")).ok()?;
        let (major, minor) = numbers.trim().split_once(':')?;
        let rdev = libc::makedev(major.parse().ok()?, minor.parse().ok()?);
        let identity = fs::metadata(&event).ok()?;
        Some(Self {
            class: class.to_path_buf(),
            event,
            sysfs: (&identity).into(),
            rdev,
        })
    }

    fn same_generation(&self) -> bool {
        fs::canonicalize(&self.class).is_ok_and(|p| p == self.event)
            && fs::metadata(&self.event).is_ok_and(|m| FileIdentity::from(&m) == self.sysfs)
    }

    fn open(self) -> Option<TargetEvdev> {
        let path = Path::new("/dev/input").join(self.class.file_name()?);
        let node = named_node_identity(&path, self.rdev)?;
        if !self.same_generation() {
            return None;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
            .ok()?;
        if char_node_identity(&file.metadata().ok()?, self.rdev) != Some(node) {
            return None;
        }
        // Validate key support again on the actual descriptor, not just sysfs.
        let keys = read_bitmap(&file, 0x20 + u32::from(EV_KEY)).ok()?;
        if !key_bit(&keys, BTN_X)
            || !key_bit(&keys, BTN_SOUTH)
            || !binding_matches(self.same_generation(), node, named_node_identity(&path, self.rdev))
        {
            return None;
        }
        // SAFETY: the owned std::fs::File has a stable, live descriptor for
        // the lifetime of AsyncFd and is never swapped or manually closed.
        let fd = unsafe { AsyncFd::register_with_interest(file, Interest::READABLE) }.ok()?;
        Some(TargetEvdev {
            fd,
            candidate: self,
            node_path: path,
            node,
            recheck_at: Instant::now() + BINDING_RECHECK,
            supports_tr: key_bit(&keys, BTN_TR),
            pending: VecDeque::new(),
            dropping: false,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sample {
    X(bool),
    South(bool),
    Tr(bool),
    Baseline((bool, bool, bool)),
}

pub(super) struct TargetEvdev {
    fd: AsyncFd<File>,
    candidate: Candidate,
    node_path: PathBuf,
    node: FileIdentity,
    recheck_at: Instant,
    supports_tr: bool,
    pending: VecDeque<Sample>,
    dropping: bool,
}

impl TargetEvdev {
    pub(super) fn discover(kinds: &[TargetKind]) -> Option<Self> {
        if kinds.is_empty() {
            return None;
        }
        let mut classes = Vec::new();
        for entry in fs::read_dir("/sys/class/input").ok()? {
            if classes.len() == 256 {
                return None; // Do not declare a unique match on a partial scan.
            }
            classes.push(entry.ok()?.path());
        }
        // D-Bus v0.83 exposes types, not devnodes: pair only a unique virtual
        // sysfs identity with a unique active target of that type. Prefer the
        // XB360 compatibility output where two targets mirror the same pad.
        for kind in [
            TargetKind::Xb360,
            TargetKind::XboxSeries,
            TargetKind::DeckUhid,
        ] {
            if kinds.iter().filter(|&&active| active == kind).count() != 1 {
                continue;
            }
            let mut matches = classes
                .iter()
                .filter_map(|path| Candidate::inspect(kind, path));
            if let Some(first) = matches.next()
                && matches.next().is_none()
                && let Some(pad) = first.open()
            {
                return Some(pad);
            }
        }
        None
    }

    pub(super) fn verify_current(&self) -> io::Result<()> {
        let current = binding_matches(
            self.candidate.same_generation(),
            self.node,
            named_node_identity(&self.node_path, self.candidate.rdev),
        );
        if current {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "virtual controller binding retired",
            ))
        }
    }

    pub(super) fn chord_snapshot(&self) -> io::Result<(bool, bool, bool)> {
        self.verify_current()?;
        let bits = read_bitmap(self.fd.get_ref(), 0x18)?;
        self.verify_current()?;
        Ok(chord_state(&bits, self.supports_tr))
    }

    // No snapshot can synthesize an edge until the post-drop baseline has
    // actually been delivered to the gate (not just queued in this reader).
    pub(super) fn synced_chord_snapshot(&self) -> io::Result<Option<(bool, bool, bool)>> {
        if self.dropping || self.pending.iter().any(|s| matches!(s, Sample::Baseline(_))) {
            self.verify_current()?;
            Ok(None)
        } else {
            self.chord_snapshot().map(Some)
        }
    }

    pub(super) async fn next(&mut self) -> io::Result<Sample> {
        loop {
            if !self.pending.is_empty() || Instant::now() >= self.recheck_at {
                let evidence = self.verify_current();
                if let Some(sample) = take_verified_sample(&mut self.pending, &mut self.dropping, evidence)? {
                    return Ok(sample);
                }
                self.recheck_at = Instant::now() + BINDING_RECHECK;
            }
            let result = {
                let mut guard = tokio::select! {
                    biased;
                    _ = sleep_until(self.recheck_at) => continue,
                    result = self.fd.readable() => result?,
                };
                guard.try_io(|fd| read_batch(fd.get_ref(), self.supports_tr, &mut self.dropping, &mut self.pending))
            };
            match result {
                Ok(Err(e)) if e.kind() != io::ErrorKind::Interrupted => return Err(e),
                Ok(_) if self.pending.is_empty() => {
                    // A stick/motion burst must not starve the other branches.
                    tokio::task::yield_now().await;
                }
                _ => {}
            }
        }
    }
}

fn binding_matches(
    same_sysfs: bool, original_node: FileIdentity, named_node: Option<FileIdentity>,
) -> bool {
    same_sysfs && named_node == Some(original_node)
}

fn take_verified_sample(
    pending: &mut VecDeque<Sample>, dropping: &mut bool, evidence: io::Result<()>,
) -> io::Result<Option<Sample>> {
    if let Err(error) = evidence {
        pending.clear();
        *dropping = false;
        // The lease already drops this fd and resets all shadow chord levels
        // on an error. Do not fabricate a physical release or a new baseline.
        return Err(error);
    }
    Ok(pending.pop_front())
}

fn key_bit(bits: &KeyMap, code: u16) -> bool {
    let bit = usize::from(code);
    bits[bit / WORD_BITS] & (1 << (bit % WORD_BITS)) != 0
}

fn read_bitmap(file: &File, request: u32) -> io::Result<KeyMap> {
    let mut bits: KeyMap = [0; 0x300 / WORD_BITS];
    // EVIOCGKEY and EVIOCGBIT are read ioctls. _IOR encodes the exact buffer size.
    // SAFETY: the fd is live and the kernel can only write into this bitmap.
    let ret = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            libc::_IOR::<KeyMap>(IOC_EVDEV, request),
            bits.as_mut_ptr(),
        )
    };
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(bits)
    }
}

fn chord_state(bits: &KeyMap, supports_tr: bool) -> (bool, bool, bool) {
    (key_bit(bits, BTN_X), key_bit(bits, BTN_SOUTH), supports_tr && key_bit(bits, BTN_TR))
}

fn chord_edge(kind: u16, code: u16, value: i32, supports_tr: bool) -> Option<Sample> {
    if kind != EV_KEY || !matches!(value, 0 | 1) {
        return None; // ignore EV_KEY repeat and unrelated records
    }
    let down = value == 1;
    match code {
        BTN_X => Some(Sample::X(down)),
        BTN_SOUTH => Some(Sample::South(down)),
        BTN_TR if supports_tr => Some(Sample::Tr(down)),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn x_edge(kind: u16, code: u16, value: i32) -> Option<bool> {
    match chord_edge(kind, code, value, false) {
        Some(Sample::X(down)) => Some(down),
        _ => None,
    }
}

// Return false after a new kernel snapshot: the rest of this read is
// already represented in it and must not be replayed as fresh presses.
fn enqueue(
    kind: u16, code: u16, value: i32, supports_tr: bool,
    dropping: &mut bool, pending: &mut VecDeque<Sample>,
    snapshot: impl FnOnce() -> io::Result<(bool, bool, bool)>,
) -> io::Result<bool> {
    if (kind, code) == (EV_SYN, SYN_DROPPED) {
        *dropping = true;
        pending.clear();
        pending.push_back(Sample::Baseline((false, false, false)));
    } else if *dropping {
        if (kind, code) == (EV_SYN, SYN_REPORT) {
            pending.push_back(Sample::Baseline(snapshot()?));
            *dropping = false;
            return Ok(false);
        }
    } else if let Some(sample) = chord_edge(kind, code, value, supports_tr) {
        pending.push_back(sample);
    }
    Ok(true)
}

fn read_batch(file: &File, supports_tr: bool, dropping: &mut bool, pending: &mut VecDeque<Sample>) -> io::Result<()> {
    let mut batch = [const { MaybeUninit::<libc::input_event>::uninit() }; 32];
    // SAFETY: batch is writable aligned storage for exactly 32 input_event records.
    let bytes = unsafe {
        libc::read(
            file.as_raw_fd(),
            batch.as_mut_ptr().cast(),
            size_of_val(&batch),
        )
    };
    if bytes < 0 {
        return Err(io::Error::last_os_error());
    }
    let bytes = bytes as usize;
    let record_size = size_of::<libc::input_event>();
    if bytes == 0 || bytes > size_of_val(&batch) || bytes % record_size != 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "virtual input stream ended",
        ));
    }
    for record in &batch[..bytes / record_size] {
        // SAFETY: the nonblocking read returned a complete kernel event here.
        let event = unsafe { record.assume_init_ref() };
        if !enqueue(event.type_, event.code, event.value, supports_tr, dropping, pending, || {
            Ok(chord_state(&read_bitmap(file, 0x18)?, supports_tr))
        })? {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn w52_same_name_or_rdev_cannot_keep_a_replaced_binding() {
        let original = FileIdentity { dev: 11, ino: 20 };
        assert!(binding_matches(true, original, Some(original)));
        assert!(!binding_matches(false, original, Some(original)));
        assert!(!binding_matches(true, original, None));
        assert!(!binding_matches(true, original, Some(FileIdentity { dev: 11, ino: 21 })));
        assert!(!binding_matches(true, original, Some(FileIdentity { dev: 12, ino: 20 })));
    }

    #[test]
    fn w52_only_live_binding_dequeues_and_disconnect_retires_pending_levels() {
        let mut pending = VecDeque::from([
            Sample::X(true),
            Sample::South(true),
            Sample::Tr(true),
            Sample::Baseline((true, true, true)),
        ]);
        let mut dropping = true;
        assert_eq!(
            take_verified_sample(&mut pending, &mut dropping, Ok(()))
                .expect("same binding"),
            Some(Sample::X(true))
        );
        let retired = Err(io::Error::from(io::ErrorKind::NotConnected));
        assert_eq!(
            take_verified_sample(&mut pending, &mut dropping, retired)
                .expect_err("retired binding")
                .kind(),
            io::ErrorKind::NotConnected
        );
        assert!(!dropping);
        assert_eq!(
            take_verified_sample(&mut pending, &mut dropping, Ok(())).expect("no replay"),
            None
        );
    }

    #[test]
    fn w52_retired_shadow_levels_cannot_hold_an_existing_drain_past_its_deadline() {
        use super::super::gate::{Gate, Key, Step};
        let now = std::time::Instant::now();
        let mut gate = Gate::default();
        assert_eq!(
            gate.profile_event_with_target_chords("ui_guide", 1.0, now, Some((false, false, true))),
            Step::Acquire
        );
        assert_eq!(gate.captured_chord(now), Step::Key(Key::Screenshot));
        assert!(gate.draining());
        assert_eq!(gate.profile_event("ui_guide", 0.0, now), Step::Ignore);
        let deadline = gate.deadline().expect("existing release limit");
        // This is the neutral reset used on a retired fd, not a fake key-up.
        gate.reset_target_chords((false, false, false));
        assert_eq!(gate.deadline(), Some(deadline));
        assert_eq!(gate.due(deadline - Duration::from_millis(1)), Step::Ignore);
        assert_eq!(gate.due(deadline), Step::Release);
        assert_eq!(gate.due(deadline), Step::Ignore);
        assert!(!gate.is_captured());
    }

    #[test]
    fn w11a_shadow_codes_and_optional_rb_capability() {
        for (code, pressed, released) in [
            (BTN_X, Sample::X(true), Sample::X(false)),
            (BTN_SOUTH, Sample::South(true), Sample::South(false)),
            (BTN_TR, Sample::Tr(true), Sample::Tr(false)),
        ] {
            assert_eq!(chord_edge(EV_KEY, code, 1, true), Some(pressed));
            assert_eq!(chord_edge(EV_KEY, code, 0, true), Some(released));
            assert_eq!(chord_edge(EV_KEY, code, 2, true), None);
            assert_eq!(chord_edge(EV_SYN, code, 1, true), None);
        }
        assert_eq!(chord_edge(EV_KEY, BTN_TR, 1, false), None);
        assert_eq!(chord_edge(EV_KEY, BTN_SOUTH, 1, false), Some(Sample::South(true)));
        let mut bits: KeyMap = [0; 0x300 / WORD_BITS];
        for code in [BTN_X, BTN_SOUTH, BTN_TR].map(usize::from) {
            bits[code / WORD_BITS] |= 1 << (code % WORD_BITS);
        }
        assert_eq!(chord_state(&bits, false), (true, true, false));
        assert_eq!(chord_state(&bits, true), (true, true, true));
    }

    #[test]
    fn w11a_dropped_stream_replaces_all_edges_with_one_full_baseline() {
        let mut q = VecDeque::from([Sample::Tr(true)]);
        let mut dropping = false;
        let mut feed = |ty, code, value| enqueue(ty, code, value, true, &mut dropping, &mut q, || Ok((true, true, true))).unwrap();
        assert!(feed(EV_SYN, SYN_DROPPED, 0));
        assert!(feed(EV_KEY, BTN_SOUTH, 1));
        assert!(!feed(EV_SYN, SYN_REPORT, 0));
        assert!(!dropping);
        assert_eq!(q, VecDeque::from([Sample::Baseline((false, false, false)), Sample::Baseline((true, true, true))]));
    }

    #[test]
    fn w9a_xbox_x_and_nintendo_north_share_one_non_repeating_edge() {
        for label in [BTN_X, BTN_NORTH] {
            assert_eq!(x_edge(EV_KEY, label, 1), Some(true));
            assert_eq!(x_edge(EV_KEY, label, 0), Some(false));
            assert_eq!(x_edge(EV_KEY, label, 2), None);
            assert_eq!(x_edge(EV_SYN, label, 1), None);
        }
        assert_eq!(x_edge(EV_KEY, 0x134, 1), None);
    }
}
