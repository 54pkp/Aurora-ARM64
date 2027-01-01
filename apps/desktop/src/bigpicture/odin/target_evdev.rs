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
const MAX_SYSFS_INPUT_ENTRIES: usize = 256;
// Also retire an idle fd if virtual-device teardown does not wake the reader.
// Edges and snapshots are checked regardless of this timer.
const BINDING_RECHECK: Duration = Duration::from_millis(250);
type KeyMap = [libc::c_ulong; 0x300 / WORD_BITS];

const TARGET_PRIORITY: [TargetKind; 3] = [
    TargetKind::Xb360,
    TargetKind::XboxSeries,
    TargetKind::DeckUhid,
];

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

    fn index(self) -> usize {
        match self {
            Self::Xb360 => 0,
            Self::XboxSeries => 1,
            Self::DeckUhid => 2,
        }
    }

    fn classify(
        input: &Path,
        virtual_input: &Path,
        virtual_uhid: &Path,
        id: [u16; 4],
        name: &str,
        phys: &str,
    ) -> Option<Self> {
        if phys.starts_with("aurora-vpad/") {
            return None;
        }
        if input.starts_with(virtual_input) && phys.is_empty() {
            match (id, name) {
                ([3, 0x045e, 0x028e, 1], "Microsoft X-Box 360 pad") => Some(Self::Xb360),
                ([3, 0x045e, 0x0b12, 1], "Microsoft Xbox Series S|X Controller") => {
                    Some(Self::XboxSeries)
                }
                _ => None,
            }
        } else if input.starts_with(virtual_uhid)
            && matches!(id, [3, 0x28de, 0x12f0 | 0x1205, _])
            && matches!(
                name,
                "Generic Steam Controller" | "Steam Controller" | "Steam Deck"
            )
        {
            Some(Self::DeckUhid)
        } else {
            None
        }
    }
}

fn eligible_kinds(kinds: &[TargetKind]) -> [bool; 3] {
    let mut counts = [0usize; 3];
    for &kind in kinds {
        counts[kind.index()] += 1;
    }
    counts.map(|count| count == 1)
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

enum CandidateSlot {
    Empty,
    Unique(Candidate),
    Ambiguous,
}

struct Candidate {
    class: PathBuf,
    event: PathBuf,
    sysfs: FileIdentity,
    rdev: u64,
}

impl Candidate {
    fn inspect_entry(
        class: &Path,
        virtual_input: &Path,
        virtual_uhid: &Path,
        eligible: &[bool; 3],
        slots: &[CandidateSlot; 3],
        read_to_string: &mut impl FnMut(&Path) -> io::Result<String>,
    ) -> Option<(TargetKind, Self)> {
        let event_name = class.file_name()?.to_str()?;
        if !numbered(event_name, "event") {
            return None;
        }
        let event = fs::canonicalize(class).ok()?;
        let input = event.parent()?;
        let is_virtual_input = input.starts_with(virtual_input);
        let is_virtual_uhid = !is_virtual_input && input.starts_with(virtual_uhid);
        if event.file_name()?.to_str()? != event_name
            || !numbered(input.file_name()?.to_str()?, "input")
            || !(is_virtual_input || is_virtual_uhid)
        {
            return None;
        }
        let bus_wanted = (is_virtual_input
            && ((eligible[TargetKind::Xb360.index()]
                && !matches!(slots[TargetKind::Xb360.index()], CandidateSlot::Ambiguous))
                || (eligible[TargetKind::XboxSeries.index()]
                    && !matches!(
                        slots[TargetKind::XboxSeries.index()],
                        CandidateSlot::Ambiguous
                    ))))
            || (is_virtual_uhid
                && eligible[TargetKind::DeckUhid.index()]
                && !matches!(slots[TargetKind::DeckUhid.index()], CandidateSlot::Ambiguous));
        if !bus_wanted {
            return None;
        }
        let mut hex = |key| {
            u16::from_str_radix(read_to_string(&input.join(key)).ok()?.trim(), 16).ok()
        };
        let id = [
            hex("id/bustype")?,
            hex("id/vendor")?,
            hex("id/product")?,
            hex("id/version")?,
        ];
        let name = read_to_string(&input.join("name")).ok()?;
        let phys = read_to_string(&input.join("phys")).ok()?;
        let kind = TargetKind::classify(
            input,
            virtual_input,
            virtual_uhid,
            id,
            name.trim(),
            phys.trim(),
        )?;
        if !eligible[kind.index()] || matches!(slots[kind.index()], CandidateSlot::Ambiguous) {
            return None;
        }
        let keys = read_to_string(&input.join("capabilities/key")).ok()?;
        if !sysfs_has_key(&keys, BTN_X) || !sysfs_has_key(&keys, BTN_SOUTH) {
            return None;
        }
        // Bind the class/event path to the expected character-device number
        // before any open; re-check its generation on the opened descriptor.
        let numbers = read_to_string(&event.join("dev")).ok()?;
        let (major, minor) = numbers.trim().split_once(':')?;
        let rdev = libc::makedev(major.parse().ok()?, minor.parse().ok()?);
        let identity = fs::metadata(&event).ok()?;
        Some((
            kind,
            Self {
                class: class.to_path_buf(),
                event,
                sysfs: (&identity).into(),
                rdev,
            },
        ))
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

fn discover_in<T>(
    kinds: &[TargetKind],
    sysfs_root: &Path,
    mut read_to_string: impl FnMut(&Path) -> io::Result<String>,
    mut open: impl FnMut(Candidate) -> Option<T>,
) -> Option<T> {
    let eligible = eligible_kinds(kinds);
    if !eligible.iter().any(|&wanted| wanted) {
        return None;
    }
    let class_input = sysfs_root.join("class/input");
    let virtual_input = sysfs_root.join("devices/virtual/input");
    let virtual_uhid = sysfs_root.join("devices/virtual/misc/uhid");
    let mut slots = [
        CandidateSlot::Empty,
        CandidateSlot::Empty,
        CandidateSlot::Empty,
    ];
    let mut seen = 0usize;
    for entry in fs::read_dir(&class_input).ok()? {
        if seen == MAX_SYSFS_INPUT_ENTRIES {
            return None; // Do not declare a unique match on a partial scan.
        }
        seen += 1;
        let class = entry.ok()?.path();
        if let Some((kind, candidate)) = Candidate::inspect_entry(
            &class,
            &virtual_input,
            &virtual_uhid,
            &eligible,
            &slots,
            &mut read_to_string,
        ) {
            let slot = &mut slots[kind.index()];
            *slot = match std::mem::replace(slot, CandidateSlot::Empty) {
                CandidateSlot::Empty => CandidateSlot::Unique(candidate),
                CandidateSlot::Unique(_) | CandidateSlot::Ambiguous => CandidateSlot::Ambiguous,
            };
        }
    }
    // D-Bus v0.83 exposes types, not devnodes: pair only a unique virtual
    // sysfs identity with a unique active target of that type. Prefer the
    // XB360 compatibility output where two targets mirror the same pad.
    for kind in TARGET_PRIORITY {
        if !eligible[kind.index()] {
            continue;
        }
        if let CandidateSlot::Unique(candidate) =
            std::mem::replace(&mut slots[kind.index()], CandidateSlot::Empty)
            && let Some(pad) = open(candidate)
        {
            return Some(pad);
        }
    }
    None
}

impl TargetEvdev {
    pub(super) fn discover(kinds: &[TargetKind]) -> Option<Self> {
        discover_in(
            kinds,
            Path::new("/sys"),
            |path| fs::read_to_string(path),
            Candidate::open,
        )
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

    // Replay the decoder's samples at the same Gate boundary as the shadow
    // reader. No fd, physical controller, or D-Bus lease is used.
    fn m46z_gate_shadow(gate: &mut super::super::gate::Gate, sample: Sample, now: std::time::Instant) -> super::super::gate::Step {
        use super::super::gate::Step;
        match sample {
            Sample::X(down) => gate.target_x_shadow(down, now),
            Sample::South(down) => gate.target_south_shadow(down, now),
            Sample::Tr(down) => gate.target_tr_shadow(down, now),
            Sample::Baseline(levels) => {
                gate.reset_target_chords(levels);
                Step::Ignore
            }
        }
    }

    fn m46z_replay(
        gate: &mut super::super::gate::Gate,
        now: std::time::Instant,
        pending: &mut VecDeque<Sample>,
        dropping: &mut bool,
        supports_tr: bool,
        mut snapshot: impl FnMut() -> io::Result<(bool, bool, bool)>,
        events: &[(u16, u16, i32)],
    ) -> Vec<super::super::gate::Step> {
        for &(kind, code, value) in events {
            if !enqueue(kind, code, value, supports_tr, dropping, pending, &mut snapshot).unwrap() {
                break;
            }
        }
        let mut steps = Vec::new();
        while let Some(sample) = take_verified_sample(pending, dropping, Ok(())).unwrap() {
            steps.push(m46z_gate_shadow(gate, sample, now));
        }
        steps
    }

    #[test]
    fn m46z_partial_drop_retires_latched_rb_and_keeps_snapshot_neutral_until_fresh_edge() {
        use super::super::gate::{Gate, Key, Step};
        let now = std::time::Instant::now();
        let mut gate = Gate::default();
        let mut pending = VecDeque::new();
        let mut dropping = false;
        let no_snapshot = || panic!("unexpected snapshot request");
        assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1.0, now, None), Step::Acquire);
        assert_eq!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, true, no_snapshot, &[(EV_KEY, BTN_TR, 1)]),
            [Step::Ignore],
        );

        // Consumer sees the invalidation before SYN_REPORT arrives in a later
        // batch. The in-flight capture must not commit the old screenshot.
        assert_eq!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, true, no_snapshot, &[
                (EV_SYN, SYN_DROPPED, 0), (EV_KEY, BTN_TR, 0), (EV_KEY, BTN_SOUTH, 1),
            ]),
            [Step::Ignore],
        );
        assert!(dropping);
        assert_eq!(gate.captured_chord(now), Step::Ignore);
        assert!(gate.is_captured());

        // Snapshot says RB is still down; neither that level nor a buffered
        // trailing key or repeat may be interpreted as a new chord.
        let mut snapshots = 0;
        assert_eq!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, true, || {
                snapshots += 1;
                Ok((false, false, true))
            }, &[(EV_SYN, SYN_REPORT, 0), (EV_KEY, BTN_SOUTH, 1)]),
            [Step::Ignore],
        );
        assert_eq!(snapshots, 1);
        assert!(!dropping);
        assert_eq!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, true, no_snapshot, &[
                (EV_KEY, BTN_TR, 2), (EV_KEY, BTN_TR, 1), (EV_KEY, BTN_TR, 0), (EV_KEY, BTN_TR, 1),
            ]),
            [Step::Ignore, Step::Ignore, Step::Key(Key::Screenshot)],
        );
        assert!(gate.draining());
        assert_eq!(gate.profile_event("ui_guide", 0.0, now), Step::Ignore);
        assert_eq!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, true, no_snapshot, &[
                (EV_KEY, BTN_TR, 2), (EV_KEY, BTN_TR, 0), (EV_KEY, BTN_TR, 0),
            ]),
            [Step::Release, Step::Ignore],
        );
        assert!(!gate.is_captured());
    }

    #[test]
    fn m46z_replacement_drops_old_queue_and_never_treats_a_trigger_axis_as_rb() {
        use super::super::gate::{Gate, Key, Step};
        const EV_ABS: u16 = 3;
        const ABS_RZ: u16 = 5;
        let now = std::time::Instant::now();
        let mut gate = Gate::default();
        let mut pending = VecDeque::new();
        let mut dropping = false;
        let no_snapshot = || panic!("unexpected snapshot request");
        assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1.0, now, None), Step::Acquire);
        assert_eq!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, true, no_snapshot, &[(EV_KEY, BTN_TR, 1)]),
            [Step::Ignore],
        );
        assert!(enqueue(EV_KEY, BTN_SOUTH, 1, true, &mut dropping, &mut pending, no_snapshot).unwrap());
        let old = FileIdentity { dev: 11, ino: 20 };
        let new = FileIdentity { dev: 11, ino: 21 };
        assert!(!binding_matches(true, old, Some(new)));
        let retired = Err(io::Error::from(io::ErrorKind::NotConnected));
        assert_eq!(take_verified_sample(&mut pending, &mut dropping, retired).unwrap_err().kind(), io::ErrorKind::NotConnected);
        assert!(pending.is_empty());
        // Match the reader's retirement and rebind boundaries. The new target
        // has no digital RB even though its analog right trigger emits samples.
        gate.reset_target_chords((false, false, false));
        let mut bits: KeyMap = [0; 0x300 / WORD_BITS];
        let tr = usize::from(BTN_TR);
        bits[tr / WORD_BITS] |= 1 << (tr % WORD_BITS);
        let levels = chord_state(&bits, false);
        assert_eq!(levels, (false, false, false));
        gate.reset_target_chords(levels);
        assert_eq!(gate.captured_chord(now), Step::Ignore);
        assert!(binding_matches(true, new, Some(new)));
        assert!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, false, no_snapshot, &[
                (EV_ABS, ABS_RZ, 0), (EV_ABS, ABS_RZ, 255), (EV_ABS, ABS_RZ, 0),
                (EV_KEY, BTN_TR, 1), (EV_KEY, BTN_TR, 2), (EV_KEY, BTN_TR, 0),
            ]).is_empty()
        );
        // A supported, fresh face-button chord still works on the new target.
        assert_eq!(
            m46z_replay(&mut gate, now, &mut pending, &mut dropping, false, no_snapshot, &[(EV_KEY, BTN_SOUTH, 1)]),
            [Step::Key(Key::Quick)],
        );
    }

    fn bitmap_with_keys(codes: &[u16]) -> String {
        let mut words: KeyMap = [0; 0x300 / WORD_BITS];
        for &code in codes {
            let bit = usize::from(code);
            words[bit / WORD_BITS] |= 1 << (bit % WORD_BITS);
        }
        words
            .iter()
            .rev()
            .map(|w| format!("{w:x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    struct SyntheticSysfs {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl SyntheticSysfs {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = fs::canonicalize(dir.path()).expect("canonicalize tempdir");
            fs::create_dir_all(root.join("class/input")).expect("class/input");
            fs::create_dir_all(root.join("devices/virtual/input")).expect("virtual/input");
            fs::create_dir_all(root.join("devices/virtual/misc/uhid")).expect("virtual/uhid");
            Self { _dir: dir, root }
        }

        #[allow(clippy::too_many_arguments)]
        fn add_event(
            &self,
            event_num: usize,
            input_dir: PathBuf,
            id: [u16; 4],
            name: &str,
            phys: &str,
            key_bitmap: &str,
            dev: &str,
        ) -> (PathBuf, PathBuf, PathBuf) {
            let event_name = format!("event{event_num}");
            let event_dir = input_dir.join(&event_name);
            fs::create_dir_all(input_dir.join("id")).expect("id dir");
            fs::create_dir_all(input_dir.join("capabilities")).expect("capabilities dir");
            fs::create_dir_all(&event_dir).expect("event dir");
            fs::write(input_dir.join("id/bustype"), format!("{:04x}\n", id[0])).unwrap();
            fs::write(input_dir.join("id/vendor"), format!("{:04x}\n", id[1])).unwrap();
            fs::write(input_dir.join("id/product"), format!("{:04x}\n", id[2])).unwrap();
            fs::write(input_dir.join("id/version"), format!("{:04x}\n", id[3])).unwrap();
            fs::write(input_dir.join("name"), format!("{name}\n")).unwrap();
            fs::write(input_dir.join("phys"), format!("{phys}\n")).unwrap();
            fs::write(input_dir.join("capabilities/key"), format!("{key_bitmap}\n")).unwrap();
            fs::write(event_dir.join("dev"), format!("{dev}\n")).unwrap();
            let class_link = self.root.join("class/input").join(&event_name);
            std::os::unix::fs::symlink(&event_dir, &class_link).expect("symlink event");
            (class_link, input_dir, event_dir)
        }

        #[allow(clippy::too_many_arguments)]
        fn add_virtual_input(
            &self,
            event_num: usize,
            input_num: usize,
            id: [u16; 4],
            name: &str,
            phys: &str,
            key_bitmap: &str,
            dev: &str,
        ) -> (PathBuf, PathBuf, PathBuf) {
            let input_dir = self
                .root
                .join("devices/virtual/input")
                .join(format!("input{input_num}"));
            self.add_event(event_num, input_dir, id, name, phys, key_bitmap, dev)
        }

        #[allow(clippy::too_many_arguments)]
        fn add_uhid(
            &self,
            event_num: usize,
            uhid_subdir: &str,
            input_num: usize,
            id: [u16; 4],
            name: &str,
            phys: &str,
            key_bitmap: &str,
            dev: &str,
        ) -> (PathBuf, PathBuf, PathBuf) {
            let input_dir = self
                .root
                .join("devices/virtual/misc/uhid")
                .join(uhid_subdir)
                .join(format!("input/input{input_num}"));
            self.add_event(event_num, input_dir, id, name, phys, key_bitmap, dev)
        }
    }

    #[test]
    fn w53_single_pass_enumeration_reuses_observations_when_first_kind_absent_and_later_hits() {
        use std::collections::HashMap;

        let sysfs = SyntheticSysfs::new();
        let valid_keys = bitmap_with_keys(&[BTN_X, BTN_SOUTH]);
        fs::write(sysfs.root.join("class/input/mice"), "").unwrap();
        fs::write(sysfs.root.join("class/input/js0"), "").unwrap();
        let (_phys_class, phys_input, _phys_event) = sysfs.add_event(
            90,
            sysfs.root.join("devices/platform/i8042/serio0/input/input90"),
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "",
            &valid_keys,
            "13:154",
        );
        let (_mouse_class, mouse_input, _mouse_event) = sysfs.add_virtual_input(
            1,
            1,
            [3, 0x1234, 0x5678, 1],
            "Virtual Mouse",
            "",
            &valid_keys,
            "13:65",
        );
        let (_vpad_class, vpad_input, _vpad_event) = sysfs.add_virtual_input(
            2,
            2,
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "aurora-vpad/0",
            &valid_keys,
            "13:66",
        );
        let (deck_class, _deck_input, deck_event) = sysfs.add_uhid(
            3,
            "0005:28DE:12F0.0001",
            3,
            [3, 0x28de, 0x12f0, 1],
            "Steam Deck",
            "",
            &valid_keys,
            "13:67",
        );

        let all_kinds = [TargetKind::Xb360, TargetKind::XboxSeries, TargetKind::DeckUhid];
        let mut reads: HashMap<PathBuf, usize> = HashMap::new();
        let picked = discover_in(
            &all_kinds,
            &sysfs.root,
            |path| {
                *reads.entry(path.to_path_buf()).or_default() += 1;
                fs::read_to_string(path)
            },
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("DeckUhid should match when Xb360 and XboxSeries are absent");
        assert_eq!(picked.class, deck_class);
        assert_eq!(picked.rdev, libc::makedev(13, 67));
        assert!(
            reads.values().all(|&count| count == 1),
            "single fresh enumeration must read each sysfs attribute at most once: {reads:?}"
        );
        assert!(reads.keys().all(|p| !p.starts_with(&phys_input)));
        assert!(!reads.contains_key(&mouse_input.join("capabilities/key")));
        assert!(!reads.contains_key(&vpad_input.join("capabilities/key")));
        assert_eq!(reads.get(&deck_event.join("dev")), Some(&1));

        // Priority order: XboxSeries beats DeckUhid, and Xb360 beats both, still in one pass.
        let (series_class, _series_input, _series_event) = sysfs.add_virtual_input(
            4,
            4,
            [3, 0x045e, 0x0b12, 1],
            "Microsoft Xbox Series S|X Controller",
            "",
            &valid_keys,
            "13:68",
        );
        reads.clear();
        let picked = discover_in(
            &all_kinds,
            &sysfs.root,
            |path| {
                *reads.entry(path.to_path_buf()).or_default() += 1;
                fs::read_to_string(path)
            },
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("XboxSeries should beat DeckUhid");
        assert_eq!(picked.class, series_class);
        assert!(reads.values().all(|&count| count == 1));

        let (xb_class, _xb_input, _xb_event) = sysfs.add_virtual_input(
            5,
            5,
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "",
            &valid_keys,
            "13:69",
        );
        reads.clear();
        let picked = discover_in(
            &all_kinds,
            &sysfs.root,
            |path| {
                *reads.entry(path.to_path_buf()).or_default() += 1;
                fs::read_to_string(path)
            },
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("Xb360 should beat XboxSeries and DeckUhid");
        assert_eq!(picked.class, xb_class);
        assert!(reads.values().all(|&count| count == 1));

        // When only DeckUhid is active, virtual/input nodes need not be read at all.
        reads.clear();
        let picked = discover_in(
            &[TargetKind::DeckUhid],
            &sysfs.root,
            |path| {
                *reads.entry(path.to_path_buf()).or_default() += 1;
                fs::read_to_string(path)
            },
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("DeckUhid alone should match");
        assert_eq!(picked.class, deck_class);
        assert!(
            reads
                .keys()
                .all(|p| !p.starts_with(sysfs.root.join("devices/virtual/input")))
        );
    }

    #[test]
    fn w53_duplicate_identity_rejects_ambiguous_kind_and_falls_through_without_rescan() {
        use std::collections::HashMap;

        let sysfs = SyntheticSysfs::new();
        let valid_keys = bitmap_with_keys(&[BTN_X, BTN_SOUTH]);
        let missing_x = bitmap_with_keys(&[BTN_SOUTH]);
        let (xb0_class, _, _) = sysfs.add_virtual_input(
            0,
            0,
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "",
            &valid_keys,
            "13:64",
        );
        // A sibling missing BTN_X is not a valid candidate and must not cause ambiguity.
        sysfs.add_virtual_input(
            1,
            1,
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "",
            &missing_x,
            "13:65",
        );
        let picked = discover_in(
            &[TargetKind::Xb360],
            &sysfs.root,
            |path| fs::read_to_string(path),
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("invalid sibling must not make unique Xb360 ambiguous");
        assert_eq!(picked.class, xb0_class);

        // Duplicate D-Bus target kinds must return None without reading sysfs.
        let mut reads: HashMap<PathBuf, usize> = HashMap::new();
        assert!(
            discover_in(
                &[TargetKind::Xb360, TargetKind::Xb360],
                &sysfs.root,
                |path| {
                    *reads.entry(path.to_path_buf()).or_default() += 1;
                    fs::read_to_string(path)
                },
                |candidate| candidate.same_generation().then_some(candidate),
            )
            .is_none()
        );
        assert!(reads.is_empty());

        // Adding a second valid Xb360 makes Xb360 ambiguous; reject Xb360 alone,
        // and fall through to unique DeckUhid in the same single pass.
        sysfs.add_virtual_input(
            2,
            2,
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "",
            &valid_keys,
            "13:66",
        );
        let (deck_class, _, _) = sysfs.add_uhid(
            3,
            "0005:28DE:1205.0001",
            3,
            [3, 0x28de, 0x1205, 1],
            "Steam Controller",
            "",
            &valid_keys,
            "13:67",
        );
        assert!(
            discover_in(
                &[TargetKind::Xb360],
                &sysfs.root,
                |path| fs::read_to_string(path),
                |candidate| candidate.same_generation().then_some(candidate),
            )
            .is_none()
        );

        reads.clear();
        let picked = discover_in(
            &[TargetKind::Xb360, TargetKind::DeckUhid],
            &sysfs.root,
            |path| {
                *reads.entry(path.to_path_buf()).or_default() += 1;
                fs::read_to_string(path)
            },
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("ambiguous Xb360 must fall through to unique DeckUhid");
        assert_eq!(picked.class, deck_class);
        assert!(reads.values().all(|&count| count == 1));
    }

    #[test]
    fn w53_replacement_during_enumeration_is_rejected_at_open_and_preserves_fallback() {
        use std::cell::Cell;
        use std::collections::HashMap;

        let sysfs = SyntheticSysfs::new();
        let valid_keys = bitmap_with_keys(&[BTN_X, BTN_SOUTH]);
        let (xb_class, xb_input, xb_event) = sysfs.add_virtual_input(
            0,
            0,
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "",
            &valid_keys,
            "13:64",
        );
        let (deck_class, _deck_input, _deck_event) = sysfs.add_uhid(
            1,
            "0005:28DE:12F0.0002",
            1,
            [3, 0x28de, 0x12f0, 1],
            "Generic Steam Controller",
            "",
            &valid_keys,
            "13:65",
        );

        // Replace event0's sysfs inode while enumeration is still in progress
        // (keeping the old directory renamed so tmpfs/ext4 cannot reuse its inode).
        let saw_xb_dev = Cell::new(false);
        let replaced = Cell::new(false);
        let replace_xb_inode = || {
            if !replaced.replace(true) {
                fs::rename(&xb_event, xb_event.with_file_name("event0.retired")).unwrap();
                fs::create_dir(&xb_event).unwrap();
                fs::write(xb_event.join("dev"), "13:64\n").unwrap();
            }
        };
        let mut reads: HashMap<PathBuf, usize> = HashMap::new();
        let picked = discover_in(
            &[TargetKind::Xb360, TargetKind::DeckUhid],
            &sysfs.root,
            |path| {
                *reads.entry(path.to_path_buf()).or_default() += 1;
                if saw_xb_dev.get() && !path.starts_with(&xb_input) {
                    replace_xb_inode();
                }
                let content = fs::read_to_string(path);
                if path == xb_event.join("dev") {
                    saw_xb_dev.set(true);
                }
                content
            },
            |candidate| {
                if candidate.class == xb_class {
                    replace_xb_inode();
                }
                candidate.same_generation().then_some(candidate)
            },
        )
        .expect("replaced Xb360 must be rejected at open and fall through to DeckUhid");
        assert!(replaced.get());
        assert_eq!(picked.class, deck_class);
        assert!(reads.values().all(|&count| count == 1));

        // A subsequent attempt performs a fresh enumeration and sees the new inode.
        let fresh = discover_in(
            &[TargetKind::Xb360],
            &sysfs.root,
            |path| fs::read_to_string(path),
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("next attempt must enumerate freshly");
        assert_eq!(fresh.class, xb_class);

        // Symlink retargeting during enumeration must also be rejected when no fallback exists.
        let retargeted = Cell::new(false);
        let replacement_dir = sysfs.root.join("devices/virtual/input/input99/event0");
        fs::create_dir_all(&replacement_dir).unwrap();
        let res = discover_in(
            &[TargetKind::Xb360],
            &sysfs.root,
            |path| fs::read_to_string(path),
            |candidate| {
                if !retargeted.replace(true) {
                    fs::remove_file(&xb_class).unwrap();
                    std::os::unix::fs::symlink(&replacement_dir, &xb_class).unwrap();
                }
                candidate.same_generation().then_some(candidate)
            },
        );
        assert!(retargeted.get());
        assert!(res.is_none());
    }

    #[test]
    fn w53_enumeration_enforces_256_entry_boundary() {
        let sysfs = SyntheticSysfs::new();
        let valid_keys = bitmap_with_keys(&[BTN_X, BTN_SOUTH]);
        let (xb_class, _, _) = sysfs.add_virtual_input(
            0,
            0,
            [3, 0x045e, 0x028e, 1],
            "Microsoft X-Box 360 pad",
            "",
            &valid_keys,
            "13:64",
        );
        for i in 0..(MAX_SYSFS_INPUT_ENTRIES - 1) {
            fs::write(sysfs.root.join("class/input").join(format!("dummy{i}")), "").unwrap();
        }
        let picked = discover_in(
            &[TargetKind::Xb360],
            &sysfs.root,
            |path| fs::read_to_string(path),
            |candidate| candidate.same_generation().then_some(candidate),
        )
        .expect("exactly 256 entries must succeed");
        assert_eq!(picked.class, xb_class);

        fs::write(sysfs.root.join("class/input/dummy_overflow"), "").unwrap();
        assert!(
            discover_in(
                &[TargetKind::Xb360],
                &sysfs.root,
                |path| fs::read_to_string(path),
                |candidate| candidate.same_generation().then_some(candidate),
            )
            .is_none(),
            "more than 256 entries must refuse a partial scan"
        );
    }

    #[test]
    fn w53_hotplug_reselection_requires_complete_unique_fresh_metadata() {
        let sysfs = SyntheticSysfs::new();
        let keys = bitmap_with_keys(&[BTN_X, BTN_SOUTH]);
        let name = "Microsoft X-Box 360 pad";
        let id = [3, 0x045e, 0x028e, 1];
        let (preferred, input, event) =
            sysfs.add_virtual_input(7, 7, id, name, "", &keys, "13:71");
        let (fallback, _, _) = sysfs.add_uhid(
            8, "0005:28DE:12F0.0007", 8, [3, 0x28de, 0x12f0, 1], "Steam Deck", "", &keys, "13:72",
        );
        let discover = |kinds: &[TargetKind]| {
            let mut opened = Vec::new();
            let chosen = discover_in(
                kinds, &sysfs.root, |path| fs::read_to_string(path),
                |candidate| {
                    opened.push(candidate.class.clone());
                    candidate.same_generation().then_some(candidate)
                },
            );
            (chosen, opened)
        };
        let kinds = [TargetKind::Xb360, TargetKind::DeckUhid];
        let (original, opened) = discover(&kinds);
        let original = original.expect("unique preferred virtual target");
        assert_eq!(opened, [preferred.clone()]);

        // At the same class path and device number, the newly published
        // directory is a separate binding even before its metadata is ready.
        fs::rename(&event, event.with_file_name("event7.retired")).unwrap();
        fs::create_dir(&event).unwrap();
        fs::write(event.join("dev"), "13:71\n").unwrap();
        let product = input.join("id/product");
        fs::remove_file(&product).unwrap();
        assert!(!original.same_generation());
        let (partial, opened) = discover(&kinds);
        assert_eq!(partial.unwrap().class, fallback);
        assert_eq!(
            opened,
            [fallback.clone()],
            "incomplete identity never reaches open"
        );

        fs::write(&product, "028e\n").unwrap();
        let (duplicate, _, _) =
            sysfs.add_virtual_input(9, 9, id, name, "", &keys, "13:73");
        let (ambiguous, opened) = discover(&kinds);
        assert_eq!(ambiguous.unwrap().class, fallback);
        assert_eq!(
            opened,
            [fallback.clone()],
            "duplicate identity never reaches open"
        );
        let (duplicate_listing, opened) =
            discover(&[TargetKind::Xb360, TargetKind::Xb360, TargetKind::DeckUhid]);
        assert_eq!(duplicate_listing.unwrap().class, fallback);
        assert_eq!(opened, [fallback]);

        fs::remove_file(&duplicate).unwrap();
        let (fresh, opened) = discover(&kinds);
        let fresh = fresh.expect("next scan can select the now unique replacement");
        assert_eq!(opened, [preferred.clone()]);
        assert_eq!(fresh.class, original.class);
        assert_eq!(fresh.event, original.event);
        assert_eq!(fresh.rdev, original.rdev);
        assert_ne!(fresh.sysfs, original.sysfs);
        assert!(fresh.same_generation());
        assert!(
            !original.same_generation(),
            "fresh selection cannot revive the retired binding"
        );
    }
}
