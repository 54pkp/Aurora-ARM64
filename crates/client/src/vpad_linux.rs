use super::{RelativeMotion, VirtualPadState};
use libc::{_IO, _IOW, _IOWR, input_event, uinput_ff_erase, uinput_ff_upload, uinput_user_dev};
use std::{
    fs::{File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    time::{Duration, Instant},
};

const U: u32 = b'U' as u32;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const EV_FF: u16 = 21;
const FF_RUMBLE: u16 = 0x50;
const EV_UINPUT: u16 = 0x101;
// Linux xpad uses BTN_X (alias BTN_NORTH) for X and BTN_Y (BTN_WEST) for Y.
const BUTTONS: [(u16, u16); 11] = [
    (0x1000, 0x130),
    (0x2000, 0x131),
    (0x4000, 0x133),
    (0x8000, 0x134),
    (0x0100, 0x136),
    (0x0200, 0x137),
    (0x0020, 0x13a),
    (0x0010, 0x13b),
    (0x0400, 0x13c),
    (0x0040, 0x13d),
    (0x0080, 0x13e),
];
const AXES: [u16; 8] = [0, 1, 3, 4, 2, 5, 16, 17];

fn open() -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/uinput")
}
pub fn is_available() -> bool {
    open().is_ok()
}

fn checked(rc: libc::c_int) -> io::Result<()> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn axis_values(s: VirtualPadState) -> [i32; 8] {
    let bit = |mask: u16| i32::from(s.buttons & mask != 0);
    [
        s.lx.into(),
        s.ly.saturating_neg().into(),
        s.rx.into(),
        s.ry.saturating_neg().into(),
        s.lt.into(),
        s.rt.into(),
        bit(8) - bit(4),
        bit(2) - bit(1),
    ]
}

#[derive(Debug, PartialEq, Eq)]
enum FeedbackRead { Record, Empty, Interrupted }

fn feedback_read_result(n: isize, error: Option<io::Error>) -> Result<FeedbackRead, String> {
    if n == size_of::<input_event>() as isize { return Ok(FeedbackRead::Record); }
    if n >= 0 { return Err("incomplete virtual pad feedback record".into()); }
    let error = error.ok_or_else(|| "virtual pad read failed without error".to_string())?;
    match error.kind() {
        io::ErrorKind::WouldBlock => Ok(FeedbackRead::Empty),
        io::ErrorKind::Interrupted => Ok(FeedbackRead::Interrupted),
        _ => Err(error.to_string()),
    }
}

const FF_SLOTS: usize = 16;
// The unchanged physical feedback consumer sends a 30s command for nonzero
// strengths. Refresh only a still-live composite before that command expires.
const RUMBLE_REFRESH: Duration = Duration::from_secs(20);
type Motors = (u16, u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RumbleEffect {
    motors: Motors,
    delay_ms: u16,
    length_ms: u16,
}

impl RumbleEffect {
    // One repeat is a delay then a finite active interval. Compute the phase
    // using elapsed time and the actual positive EV_FF count, not a loop,
    // allocation, wall clock, or an arbitrary 30s actuator duration.
    fn active_at(self, count: u32, elapsed: Duration) -> Option<bool> {
        if count == 0 || self.length_ms == 0 { return None; }
        let delay = u128::from(self.delay_ms);
        let cycle = delay + u128::from(self.length_ms);
        let elapsed = elapsed.as_millis();
        if elapsed >= cycle * u128::from(count) { return None; }
        Some(elapsed % cycle >= delay)
    }
}

#[derive(Clone, Copy)]
struct RumblePlay {
    start: Instant,
    count: u32,
    announced: bool,
}

#[derive(Clone, Copy, Default)]
struct RumbleSlot {
    uploaded: Option<RumbleEffect>,
    play: Option<RumblePlay>,
}

#[derive(Default)]
struct RumbleSchedule {
    slots: [RumbleSlot; FF_SLOTS],
    published: Motors,
    last_publish: Option<Instant>,
    // Keep a revoke barrier across bounded reads until a genuine EAGAIN.
    discarding_plays: bool,
}

impl RumbleSchedule {
    fn upload(&mut self, id: usize, effect: RumbleEffect) {
        if let Some(slot) = self.slots.get_mut(id) {
            // Replacing an ID never inherits the old generation's timer.
            *slot = RumbleSlot { uploaded: Some(effect), play: None };
        }
    }

    fn erase(&mut self, id: usize) {
        if let Some(slot) = self.slots.get_mut(id) {
            *slot = RumbleSlot::default();
        }
    }

    fn play(&mut self, id: usize, count: i32, now: Instant) {
        if let Some(slot) = self.slots.get_mut(id) {
            slot.play = (count > 0 && slot.uploaded.is_some_and(|e| e.length_ms > 0))
                .then(|| RumblePlay { start: now, count: count as u32, announced:false });
        }
    }

    // Effect cancellation is individual; neutralization/reconnect retire
    // every timer/definition. Preserve the last published vector until the
    // next poll can emit zero, unless the caller's reset owns the motor stop.
    fn retire(&mut self) {
        self.slots.fill(RumbleSlot::default());
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    // Retire only active playbacks at an ownership/permission boundary. Keep the
    // uploaded definitions: an actual later EV_FF play may reuse the very same ID.
    fn withdraw_playbacks(&mut self) {
        for slot in &mut self.slots { slot.play = None; }
        self.published = (0,0);
        self.last_publish = None;
    }

    fn output(&mut self, now: Instant) -> Option<Motors> {
        self.observed_output(now).map(|(raw,_)|raw)
    }

    fn observed_output(&mut self, now: Instant) -> Option<(Motors,bool)> {
        let mut composite: Motors = (0, 0);
        let mut started = false;
        for slot in &mut self.slots {
            let (Some(effect), Some(play)) = (slot.uploaded, slot.play) else { continue; };
            let active = now.checked_duration_since(play.start)
                .and_then(|elapsed| effect.active_at(play.count, elapsed));
            match active {
                None => slot.play = None, // expired; cannot resurrect on a subsequent poll
                Some(false) => {}
                Some(true) => {
                    if !play.announced && effect.motors != (0,0) {
                        started = true;
                        if let Some(active) = &mut slot.play { active.announced = true; }
                    }
                    composite.0 = composite.0.saturating_add(effect.motors.0);
                    composite.1 = composite.1.saturating_add(effect.motors.1);
                }
            }
        }
        let refresh = composite != (0, 0) && self.last_publish
            .and_then(|at| now.checked_duration_since(at))
            .is_some_and(|age| age >= RUMBLE_REFRESH);
        let edge = started || composite != self.published;
        if !edge && !refresh { return None; }
        self.published = composite;
        self.last_publish = Some(now);
        Some((composite,edge))
    }
}

// Offline Linux fixture uses the same FF scheduler as poll_game_feedback.
// No device, file, clock sleeps, SDL or XInput DLL is opened by the fixture.
#[cfg(test)]
pub(crate) fn recorded_feedback(raw:Motors) -> impl FnMut(Instant,bool,bool) -> Option<(Motors,bool)> {
    let mut schedule = RumbleSchedule::default();
    schedule.upload(0,RumbleEffect{motors:raw,delay_ms:0,length_ms:u16::MAX});
    move |now,play,withdraw| {
        if withdraw { schedule.withdraw_playbacks(); }
        if play { schedule.play(0,1,now); }
        schedule.observed_output(now)
    }
}

fn write_pad_state(
    previous: &mut Option<VirtualPadState>,
    state: VirtualPadState,
    write: impl FnOnce(&[input_event]) -> io::Result<()>,
) -> io::Result<bool> {
    if *previous == Some(state) {
        return Ok(false);
    }
    let mut events = [unsafe { std::mem::zeroed::<input_event>() }; 20];
    let mut n = 0;
    let mut emit = |kind, code, value| {
        events[n].type_ = kind;
        events[n].code = code;
        events[n].value = value;
        n += 1;
    };
    for (mask, key) in BUTTONS {
        if previous.is_none_or(|s| (s.buttons ^ state.buttons) & mask != 0)
        {
            emit(EV_KEY, key, i32::from(state.buttons & mask != 0));
        }
    }
    let old = previous.map(axis_values);
    for (i, v) in axis_values(state).into_iter().enumerate() {
        if old.is_none_or(|a| a[i] != v) {
            emit(EV_ABS, AXES[i], v);
        }
    }
    emit(0, 0, 0);
    *previous = None; // A partial write requires a complete state refresh.
    write(&events[..n])?;
    *previous = Some(state);
    Ok(true)
}

fn flush_pad_state(
    previous: &mut Option<VirtualPadState>,
    write: impl FnOnce(&[input_event]) -> io::Result<()>,
) -> io::Result<()> {
    *previous = None;
    write_pad_state(previous, VirtualPadState::default(), write).map(|_| ())
}

pub struct VirtualXboxPad {
    file: File,
    previous: Option<VirtualPadState>,
    effects: RumbleSchedule,
}

impl VirtualXboxPad {
    pub fn create(slot_label: &str) -> Result<Self, String> {
        Self::open_device(slot_label).map_err(|e| format!("create uinput Xbox pad: {e}"))
    }
    fn open_device(slot_label: &str) -> io::Result<Self> {
        let file = open()?;
        let fd = file.as_raw_fd();
        // Readers can exclude Aurora outputs without excluding real Microsoft pads.
        let phys = std::ffi::CString::new(format!("aurora-vpad/{slot_label}"))?;
        checked(unsafe { libc::ioctl(fd, _IOW::<*const libc::c_char>(U, 108), phys.as_ptr()) })?;
        let enable = |nr, bit: u16| {
            checked(unsafe { libc::ioctl(fd, _IOW::<i32>(U, nr), libc::c_int::from(bit)) })
        };
        for kind in [EV_KEY, EV_ABS, EV_FF] {
            enable(100, kind)?;
        }
        for (_, key) in BUTTONS {
            enable(101, key)?;
        }
        enable(107, FF_RUMBLE)?;
        let mut dev: uinput_user_dev = unsafe { std::mem::zeroed() };
        dev.id = libc::input_id {
            bustype: 3,
            vendor: 0x045e,
            product: 0x028e,
            version: 0x0110,
        };
        for (dst, src) in dev.name.iter_mut().zip(b"Microsoft X-Box 360 pad") {
            *dst = *src as _;
        }
        dev.ff_effects_max = FF_SLOTS as _;
        for axis in AXES {
            enable(103, axis)?;
            let i = usize::from(axis);
            (dev.absmin[i], dev.absmax[i], dev.absfuzz[i], dev.absflat[i]) = match axis {
                2 | 5 => (0, 255, 0, 0),
                16 | 17 => (-1, 1, 0, 0),
                _ => (-32768, 32767, 16, 128),
            };
        }
        write_records(&file, std::slice::from_ref(&dev))?;
        checked(unsafe { libc::ioctl(fd, _IO(U, 1)) })?;
        Ok(Self {
            file,
            previous: None, // First observation must write a complete current state.
            effects: RumbleSchedule::default(),
        })
    }
    pub fn update(&mut self, state: VirtualPadState) -> Result<(), String> {
        self.update_written(state).map(|_|())
    }
    /// true means a complete event batch was written, not merely deduplicated.
    pub(crate) fn update_written(&mut self, state: VirtualPadState) -> Result<bool, String> {
        let file = &self.file;
        write_pad_state(&mut self.previous, state, |records| write_records(file, records))
            .map_err(|e| e.to_string())
    }
    /// Force-write a complete neutral state (all buttons released, all sticks and
    /// triggers centered/zeroed) to `/dev/uinput`, bypassing the delta cache so
    /// no button or axis stays stuck across suspend/resume boundaries.
    pub fn flush_neutral(&mut self) -> Result<(), String> {
        self.effects.retire();
        let file = &self.file;
        flush_pad_state(&mut self.previous, |records| write_records(file, records))
            .map_err(|e| e.to_string())
    }
    pub fn poll_rumble(&mut self) -> Option<(u16, u16)> {
        match self.poll_rumble_checked() {
            Ok(motors) => motors,
            // The legacy unchecked caller cannot consume a link error; never
            // leave a previously emitted nonzero vector on its old timer.
            Err(_) => self.effects.output(Instant::now()),
        }
    }

    // A nonblocking empty queue is normal; EOF, partial records and real
    // backend errors are not. This check also detects loss while a repeated
    // input sample is deduplicated and thus has no ordinary write.
    fn read_feedback(&self) -> Result<Option<input_event>, String> {
        let mut ev: input_event = unsafe { std::mem::zeroed() };
        for _ in 0..4 {
            let n = unsafe { libc::read(self.file.as_raw_fd(), (&raw mut ev).cast(), size_of::<input_event>()) };
            match feedback_read_result(n, (n < 0).then(io::Error::last_os_error))? {
                FeedbackRead::Record => return Ok(Some(ev)),
                FeedbackRead::Empty => return Ok(None),
                FeedbackRead::Interrupted => continue,
            }
        }
        Err("virtual pad feedback interrupted repeatedly".into())
    }

    pub(crate) fn poll_rumble_checked(&mut self) -> Result<Option<(u16, u16)>, String> {
        self.poll_game_feedback(false,true).map(|v| v.map(|(raw,_)| raw))
    }

    pub(crate) fn poll_game_feedback(&mut self, withdraw: bool, allowed: bool) -> Result<Option<(Motors,bool)>, String> {
        if withdraw || !allowed { self.effects.discarding_plays = true; }
        let mut empty = false;
        let drained = (|| {
            for _ in 0..32 {
                let Some(ev) = self.read_feedback()? else { empty = true; break; };
                self.handle_feedback(ev, Instant::now())?;
            }
            Ok::<(), String>(())
        })();
        if let Err(error) = drained {
            self.effects.retire();
            return Err(error);
        }
        // An empty nonblocking read does not mean the motors stay unchanged:
        // delay starts, repeat gaps and deadlines are clock-driven too.
        if self.effects.discarding_plays {
            // Acknowledge uploads/erases, but a play already waiting at the
            // boundary cannot be attributed to the new layout/permission.
            self.effects.withdraw_playbacks();
            if empty { self.effects.discarding_plays = false; }
            return Ok(None);
        }
        Ok(self.effects.observed_output(Instant::now()))
    }

    /// Discard old connection effects without forwarding them. A grace-window
    /// handle is reusable only after a bounded drain to an actual empty queue,
    /// not after an arbitrary prefix of queued feedback.
    pub(crate) fn reset_feedback(&mut self) -> Result<(), String> {
        self.effects.reset();
        let result = (|| {
            for _ in 0..128 {
                let Some(ev) = self.read_feedback()? else { return Ok(()); };
                // Acknowledge kernel upload/erase but never publish an old
                // connection's composite, including delayed plays.
                self.handle_feedback(ev, Instant::now())?;
            }
            Err("virtual pad feedback queue did not drain".into())
        })();
        // Old uploaded definitions and timers must be gone even if draining
        // failed. The caller retains its existing motor/lease retirement.
        self.effects.reset();
        result
    }

    fn handle_feedback(&mut self, ev: input_event, now: Instant) -> Result<(), String> {
        let fd = self.file.as_raw_fd();
        match (ev.type_, ev.code) {
            (EV_UINPUT, 1) => {
                let mut up: uinput_ff_upload = unsafe { std::mem::zeroed() };
                up.request_id = ev.value as u32;
                checked(unsafe { libc::ioctl(fd, _IOWR::<uinput_ff_upload>(U, 200), &raw mut up) })
                    .map_err(|e|e.to_string())?;
                let id = up.effect.id as usize;
                let effect = if up.effect.type_ == FF_RUMBLE && id < FF_SLOTS {
                    // libc represents the kernel union as a suitably aligned integer array.
                    let rumble = unsafe { &*up.effect.u.as_ptr().cast::<libc::ff_rumble_effect>() };
                    Some(RumbleEffect {
                        motors: (rumble.strong_magnitude, rumble.weak_magnitude),
                        delay_ms: up.effect.replay.delay,
                        length_ms: up.effect.replay.length,
                    })
                } else { None };
                up.retval = if effect.is_some() { 0 } else { -libc::EINVAL };
                checked(unsafe { libc::ioctl(fd, _IOW::<uinput_ff_upload>(U, 201), &raw const up) })
                    .map_err(|e|e.to_string())?;
                if let Some(effect) = effect { self.effects.upload(id, effect); }
            }
            (EV_UINPUT, 2) => {
                let mut erase: uinput_ff_erase = unsafe { std::mem::zeroed() };
                erase.request_id = ev.value as u32;
                checked(unsafe { libc::ioctl(fd, _IOWR::<uinput_ff_erase>(U, 202), &raw mut erase) })
                    .map_err(|e|e.to_string())?;
                let id = erase.effect_id as usize;
                erase.retval = if id < FF_SLOTS { 0 } else { -libc::EINVAL };
                checked(unsafe { libc::ioctl(fd, _IOW::<uinput_ff_erase>(U, 203), &raw const erase) })
                    .map_err(|e|e.to_string())?;
                if id < FF_SLOTS { self.effects.erase(id); }
            }
            (EV_FF, id) if (id as usize) < FF_SLOTS => {
                self.effects.play(id as usize, ev.value, now);
            }
            _ => {}
        }
        Ok(())
    }
}

/// A separate libinput-recognizable relative pointer with no click producer.
/// It is opened only while the physical source is owned by the virtual route.
pub(crate) struct RelativePointer(File);

impl RelativePointer {
    pub fn create(connection: &str) -> io::Result<Self> {
        let file = open()?;
        let fd = file.as_raw_fd();
        let phys = std::ffi::CString::new(format!("aurora-vpad/gyro-{connection}"))?;
        checked(unsafe { libc::ioctl(fd, _IOW::<*const libc::c_char>(U, 108), phys.as_ptr()) })?;
        let enable = |nr, bit: u16| {
            checked(unsafe { libc::ioctl(fd, _IOW::<i32>(U, nr), libc::c_int::from(bit)) })
        };
        enable(100, EV_REL)?;
        enable(100, EV_KEY)?;
        enable(101, 0x110)?; // BTN_LEFT capability identifies a mouse; never emitted.
        enable(102, REL_X)?;
        enable(102, REL_Y)?;
        let mut dev: uinput_user_dev = unsafe { std::mem::zeroed() };
        dev.id.bustype = 6; // BUS_VIRTUAL
        for (dst, src) in dev.name.iter_mut().zip(b"Aurora Gyro Relative Pointer") {
            *dst = *src as _;
        }
        write_records(&file, std::slice::from_ref(&dev))?;
        checked(unsafe { libc::ioctl(fd, _IO(U, 1)) })?;
        Ok(Self(file))
    }

    pub fn emit(&mut self, motion: RelativeMotion) -> io::Result<()> {
        if motion.is_empty() { return Ok(()); }
        let (events, len) = relative_records(motion);
        // Relative movement isn't idempotent: never replay a partial write.
        write_records(&self.0, &events[..len])
    }
}

fn relative_records(motion: RelativeMotion) -> ([input_event; 3], usize) {
    let mut events = [unsafe { std::mem::zeroed::<input_event>() }; 3];
    let mut n = 0;
    for (code, value) in [(REL_X, motion.dx), (REL_Y, motion.dy)] {
        if value != 0 {
            events[n].type_ = EV_REL;
            events[n].code = code;
            events[n].value = value;
            n += 1;
        }
    }
    // The zero event is EV_SYN / SYN_REPORT.
    (events, n + 1)
}

impl Drop for RelativePointer {
    fn drop(&mut self) {
        unsafe { libc::ioctl(self.0.as_raw_fd(), _IO(U, 2)) };
    }
}

fn write_records<T>(file: &File, records: &[T]) -> io::Result<()> {
    let bytes = std::mem::size_of_val(records);
    let rc = unsafe { libc::write(file.as_raw_fd(), records.as_ptr().cast(), bytes) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else if rc as usize != bytes {
        Err(io::ErrorKind::WriteZero.into())
    } else {
        Ok(())
    }
}

impl Drop for VirtualXboxPad {
    fn drop(&mut self) {
        self.effects.retire();
        unsafe { libc::ioctl(self.file.as_raw_fd(), _IO(U, 2)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // In-memory writer stands in only for the kernel syscall. The event batch
    // and cached state come from the helpers used by the real backend.
    #[derive(Default)]
    struct MemoryPad {
        buttons: std::collections::BTreeMap<u16, i32>,
        axes: std::collections::BTreeMap<u16, i32>,
        syncs: usize,
    }

    impl MemoryPad {
        fn receive(&mut self, events: &[input_event]) -> io::Result<()> {
            for ev in events {
                match (ev.type_, ev.code, ev.value) {
                    (EV_KEY, code, value) => { self.buttons.insert(code, value); }
                    (EV_ABS, code, value) => { self.axes.insert(code, value); }
                    (0, 0, 0) => self.syncs += 1,
                    _ => panic!("unexpected input record"),
                }
            }
            Ok(())
        }

        fn assert_neutral(&self) {
            assert_eq!((self.buttons.len(), self.axes.len()), (11, 8));
            assert!(self.buttons.values().chain(self.axes.values()).all(|&v| v == 0));
        }
    }

    fn all_held() -> VirtualPadState {
        // All 11 key bits, right/up hat, both sticks and triggers.
        VirtualPadState {
            buttons: 0xfff9, lx: -160, ly: 270, rx: 380, ry: -490, lt: 73, rt: 91,
        }
    }

    #[test]
    fn m48a_cancel_flush_writes_full_neutral_even_when_already_neutral() {
        let mut previous = None;
        let mut endpoint = MemoryPad::default();
        let held = all_held();
        assert!(write_pad_state(&mut previous, held, |events| endpoint.receive(events)).unwrap());
        assert!(endpoint.buttons.values().all(|&value| value == 1));
        assert_eq!(endpoint.axes[&16], 1);
        assert_eq!(endpoint.axes[&17], -1);
        assert_eq!(endpoint.axes[&2], 73);
        assert_eq!(endpoint.axes[&5], 91);
        assert!(!write_pad_state(&mut previous, held, |_| panic!("duplicate write")).unwrap());
        for syncs in 2..=3 {
            flush_pad_state(&mut previous, |events| {
                assert_eq!(events.len(), 20, "forced neutral must carry every key and axis plus sync");
                assert_eq!(events.last().map(|e| (e.type_, e.code, e.value)), Some((0, 0, 0)));
                endpoint.receive(events)
            }).unwrap();
            assert_eq!(previous, Some(VirtualPadState::default()));
            endpoint.assert_neutral();
            assert_eq!(endpoint.syncs, syncs);
        }
        assert!(!write_pad_state(&mut previous, VirtualPadState::default(), |_| panic!("duplicate neutral")).unwrap());
    }

    #[test]
    fn m48a_failed_partial_release_invalidates_the_cache_before_retry() {
        let mut previous = None;
        let mut endpoint = MemoryPad::default();
        let held = all_held();
        write_pad_state(&mut previous, held, |events| endpoint.receive(events)).unwrap();
        let err = flush_pad_state(&mut previous, |events| {
            endpoint.receive(&events[..1])?; // short write before SYN_REPORT
            Err(io::ErrorKind::WriteZero.into())
        }).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
        assert_eq!(previous, None, "partial release is not a committed observation");
        assert_eq!(endpoint.syncs, 1);
        assert_eq!(endpoint.buttons[&0x130], 0);
        assert_eq!(endpoint.buttons[&0x131], 1);
        assert!(write_pad_state(&mut previous, VirtualPadState::default(), |events| {
            assert_eq!(events.len(), 20);
            endpoint.receive(events)
        }).unwrap());
        endpoint.assert_neutral();
        assert_eq!(endpoint.syncs, 2);
    }

    #[test]
    fn m48a_rebuilt_endpoint_gets_current_snapshot_without_old_held_state() {
        let held = all_held();
        let mut retired = None;
        let mut old = MemoryPad::default();
        write_pad_state(&mut retired, held, |events| old.receive(events)).unwrap();
        let err = flush_pad_state(&mut retired, |_| Err(io::ErrorKind::BrokenPipe.into())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(retired, None);
        // Rebuilt endpoint starts as open_device does: no prior observation.
        let mut current = None;
        let mut new = MemoryPad::default();
        let first = VirtualPadState { buttons: 0x2000, rx: 42, ..VirtualPadState::default() };
        assert!(write_pad_state(&mut current, first, |events| {
            assert_eq!(events.len(), 20);
            new.receive(events)
        }).unwrap());
        assert_eq!(new.syncs, 1);
        assert_eq!(current, Some(first));
        assert_eq!(new.buttons[&0x131], 1);
        assert!(new.buttons.iter().filter(|&(&key, _)| key != 0x131).all(|(_, &value)| value == 0));
        assert_eq!(new.axes[&3], 42);
        assert!(new.axes.iter().filter(|&(&axis, _)| axis != 3).all(|(_, &value)| value == 0));
        assert!(!write_pad_state(&mut current, first, |_| panic!("duplicate current state")).unwrap());
        assert_eq!(old.syncs, 1);
    }

    #[test]
    fn m48a_failed_delta_does_not_suppress_the_previously_seen_state() {
        let held = all_held();
        let mut previous = None;
        let mut endpoint = MemoryPad::default();
        write_pad_state(&mut previous, held, |events| endpoint.receive(events)).unwrap();
        let released = VirtualPadState { buttons: held.buttons & !0x1000, ..held };
        let err = write_pad_state(&mut previous, released, |events| {
            endpoint.receive(&events[..1])?;
            Err(io::ErrorKind::WriteZero.into())
        }).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
        assert_eq!(endpoint.buttons[&0x130], 0);
        assert_eq!(previous, None);
        assert!(write_pad_state(&mut previous, held, |events| {
            assert_eq!(events.len(), 20);
            endpoint.receive(events)
        }).unwrap(), "previously seen state must not deduplicate after an uncommitted delta");
        assert_eq!(endpoint.buttons[&0x130], 1);
        assert_eq!(endpoint.syncs, 2);
    }

    fn effect(low: u16, high: u16, delay_ms: u16, length_ms: u16) -> RumbleEffect {
        RumbleEffect { motors: (low, high), delay_ms, length_ms }
    }

    #[test]
    fn w53_linux_ff_distinguishes_same_strength_new_play_from_refresh_and_withdrawn_timer() {
        let mut s = RumbleSchedule::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        s.upload(0,effect(1000,2000,0,u16::MAX));
        s.play(0,2,t);
        assert_eq!(s.observed_output(t),Some(((1000,2000),true)));
        assert_eq!(s.observed_output(at(100)),None);
        assert_eq!(s.observed_output(at(20_000)),Some(((1000,2000),false)));
        s.play(0,1,at(20_010));
        assert_eq!(s.observed_output(at(20_010)),Some(((1000,2000),true)));
        s.upload(1,effect(100,100,100,100));
        s.play(1,2,at(20_100));
        s.withdraw_playbacks();
        assert_eq!(s.observed_output(at(20_200)),None);
        assert_eq!(s.observed_output(at(50_200)),None);
        s.play(0,1,at(50_210)); // old definition is not itself a play; new kernel edge is
        assert_eq!(s.observed_output(at(50_210)),Some(((1000,2000),true)));
    }

    #[test]
    fn w52_rumble_short_pulse_expires_on_empty_poll_at_exclusive_deadline() {
        let mut schedule = RumbleSchedule::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        schedule.upload(0, effect(900, 250, 0, 80));
        assert_eq!(schedule.output(t), None); // upload is not play
        schedule.play(0, 1, t);
        assert_eq!(schedule.output(t), Some((900, 250)));
        assert_eq!(schedule.output(at(79)), None);
        assert_eq!(schedule.output(at(80)), Some((0, 0))); // no EV_FF stop needed
        assert_eq!(schedule.output(at(81)), None);
        assert!(schedule.slots[0].play.is_none());
    }

    #[test]
    fn w52_rumble_repeats_own_delay_gaps_and_exact_final_end() {
        let mut schedule = RumbleSchedule::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        schedule.upload(1, effect(10, 20, 30, 80));
        schedule.play(1, 2, t);
        for (ms, expected) in [
            (0, None), (29, None), (30, Some((10, 20))), (109, None),
            (110, Some((0, 0))), (139, None), (140, Some((10, 20))),
            (219, None), (220, Some((0, 0))), (221, None),
        ] {
            assert_eq!(schedule.output(at(ms)), expected, "at {ms}ms");
        }
        let extreme = effect(1, 1, u16::MAX, u16::MAX);
        let count = i32::MAX as u32;
        let total = 2 * u64::from(u16::MAX) * u64::from(count);
        assert_eq!(extreme.active_at(count, Duration::from_millis(total - 1)), Some(true));
        assert_eq!(extreme.active_at(count, Duration::from_millis(total)), None);
        assert_eq!(effect(1, 1, 0, 0).active_at(count, Duration::ZERO), None);
    }

    #[test]
    fn w52_rumble_overlap_saturates_channels_and_stop_erase_only_own_slot() {
        let mut schedule = RumbleSchedule::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        schedule.upload(0, effect(60_000, 500, 0, 200));
        schedule.upload(15, effect(10_000, 40_000, 20, 80));
        schedule.play(0, 1, t);
        schedule.play(15, 1, t);
        assert_eq!(schedule.output(t), Some((60_000, 500)));
        assert_eq!(schedule.output(at(20)), Some((u16::MAX, 40_500)));
        schedule.play(0, 0, at(30));
        assert_eq!(schedule.output(at(30)), Some((10_000, 40_000)));
        schedule.play(0, 1, at(40)); // restart this ID independently
        assert_eq!(schedule.output(at(40)), Some((u16::MAX, 40_500)));
        schedule.erase(15);
        assert_eq!(schedule.output(at(50)), Some((60_000, 500)));
        schedule.play(15, 1, at(60)); // erased ID cannot play
        assert_eq!(schedule.output(at(60)), None);
        assert_eq!(schedule.output(at(240)), Some((0, 0)));
    }

    #[test]
    fn w52_rumble_reupload_zero_length_invalid_slot_and_retirement_never_resurrect() {
        let mut schedule = RumbleSchedule::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        schedule.upload(16, effect(65535, 65535, 0, 80));
        schedule.play(16, 1, t);
        schedule.play(10, 1, t); // absent upload
        assert_eq!(schedule.output(t), None);
        schedule.upload(3, effect(100, 200, 0, 80));
        schedule.play(3, 1, t);
        assert_eq!(schedule.output(t), Some((100, 200)));
        schedule.upload(3, effect(300, 400, 25, 10)); // retires old play
        assert_eq!(schedule.output(at(5)), Some((0, 0)));
        schedule.play(3, 1, at(6));
        assert_eq!(schedule.output(at(30)), None);
        assert_eq!(schedule.output(at(31)), Some((300, 400)));
        schedule.retire(); // explicit neutralization / link-error
        assert_eq!(schedule.output(at(32)), Some((0, 0)));
        schedule.play(3, 2, at(33)); // retired upload absent
        assert_eq!(schedule.output(at(100)), None);
        schedule.upload(4, effect(1, 2, 0, 0)); // zero-length cannot latch
        schedule.play(4, i32::MAX, at(100));
        assert_eq!(schedule.output(at(100)), None);
        schedule.upload(5, effect(22, 33, 50, 100));
        schedule.play(5, 2, at(101));
        schedule.reset(); // grace-window reconnect after caller's motor stop
        assert_eq!(schedule.output(at(151)), None);
        schedule.play(5, 1, at(151));
        assert_eq!(schedule.output(at(300)), None);
    }

    #[test]
    fn w52_rumble_refresh_only_while_proved_active_and_no_ordinary_no_event_churn() {
        let mut schedule = RumbleSchedule::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        schedule.upload(0, effect(1000, 500, 0, 65_535));
        schedule.play(0, 1, t);
        assert_eq!(schedule.output(t), Some((1000, 500)));
        assert_eq!(schedule.output(at(19_999)), None);
        assert_eq!(schedule.output(at(20_000)), Some((1000, 500)));
        assert_eq!(schedule.output(at(40_000)), Some((1000, 500)));
        assert_eq!(schedule.output(at(60_000)), Some((1000, 500)));
        assert_eq!(schedule.output(at(65_535)), Some((0, 0)));
        assert_eq!(schedule.output(at(90_000)), None);
        // Retiring an inactive delayed repeat cannot later activate it.
        schedule.upload(8, effect(1, 2, 50, 80));
        schedule.play(8, 3, at(90_001));
        schedule.play(8, -1, at(90_025));
        assert_eq!(schedule.output(at(90_100)), None);
    }

    #[test]
    fn w52_vpad_feedback_empty_is_not_backend_loss() {
        assert_eq!(feedback_read_result(size_of::<input_event>() as isize,None),Ok(FeedbackRead::Record));
        assert_eq!(feedback_read_result(-1,Some(io::ErrorKind::WouldBlock.into())),Ok(FeedbackRead::Empty));
        assert_eq!(feedback_read_result(-1,Some(io::ErrorKind::Interrupted.into())),Ok(FeedbackRead::Interrupted));
        assert!(feedback_read_result(0,None).is_err());
        assert!(feedback_read_result((size_of::<input_event>()-1) as isize,None).is_err());
        assert!(feedback_read_result(-1,Some(io::Error::from_raw_os_error(libc::ENODEV))).is_err());
        assert!(feedback_read_result(-1,Some(io::Error::from_raw_os_error(libc::EIO))).is_err());
    }

    #[test]
    fn w08_k6_relative_records_have_only_axes_and_one_sync() {
        let (events, len) = relative_records(RelativeMotion { dx: -3, dy: 0 });
        assert_eq!(len, 2);
        assert_eq!((events[0].type_, events[0].code, events[0].value), (EV_REL, REL_X, -3));
        assert_eq!((events[1].type_, events[1].code, events[1].value), (0, 0, 0));
        let (events, len) = relative_records(RelativeMotion { dx: 3, dy: -4 });
        assert_eq!(len, 3);
        assert_eq!((events[1].type_, events[1].code, events[1].value), (EV_REL, REL_Y, -4));
        assert_eq!(events[2].type_, 0);
    }

    #[test]
    fn sticks_and_hats() {
        for bits in 0..16 {
            let axes = axis_values(VirtualPadState {
                buttons: bits,
                ly: i16::MIN,
                ry: i16::MAX,
                ..Default::default()
            });
            assert_eq!((axes[1], axes[3]), (32767, -32767));
            assert_eq!(
                axes[6],
                match bits & 12 {
                    8 => 1,
                    4 => -1,
                    _ => 0,
                }
            );
            assert_eq!(
                axes[7],
                match bits & 3 {
                    2 => 1,
                    1 => -1,
                    _ => 0,
                }
            );
        }
    }
    #[test]
    fn xpad_button_map() {
        let mut by_bit = BUTTONS;
        by_bit.sort_by_key(|(mask, _)| *mask);
        assert_eq!(
            by_bit.map(|(mask, _)| mask),
            [16, 32, 64, 128, 256, 512, 1024, 4096, 8192, 16384, 32768]
        );
        assert_eq!(
            by_bit.map(|(_, key)| key),
            [315, 314, 317, 318, 310, 311, 316, 304, 305, 307, 308]
        );
    }
    #[test]
    fn remapped_back_paddles_target_valid_uinput_xpad_buttons() {
        let bindings = crate::input_config::BackPaddleBindings {
            l4: "A".to_owned(),
            r4: "B".to_owned(),
            l5: "L3".to_owned(),
            r5: "R3".to_owned(),
        };
        let mask = bindings.remap_buttons([true, true, true, true]);
        assert_eq!(mask, 0x1000 | 0x2000 | 0x0040 | 0x0080);
        for bit in [0x1000u16, 0x2000, 0x0040, 0x0080] {
            assert!(
                BUTTONS.iter().any(|&(m, _)| m == bit),
                "uinput xpad map missing paddle target bit 0x{bit:04x}"
            );
        }
    }
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn linux_uapi_numbers() {
        assert_eq!([_IO(U, 1), _IO(U, 2)], [0x5501, 0x5502]);
        assert_eq!(
            [100, 101, 103, 107].map(|n| _IOW::<i32>(U, n)),
            [0x40045564, 0x40045565, 0x40045567, 0x4004556b]
        );
        assert_eq!(_IOWR::<uinput_ff_upload>(U, 200), 0xc06855c8);
        assert_eq!(_IOW::<uinput_ff_upload>(U, 201), 0x406855c9);
        assert_eq!(_IOWR::<uinput_ff_erase>(U, 202), 0xc00c55ca);
        assert_eq!(_IOW::<uinput_ff_erase>(U, 203), 0x400c55cb);
    }
}
