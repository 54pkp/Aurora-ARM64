use super::{RelativeMotion, VirtualPadState};
use libc::{_IO, _IOW, _IOWR, input_event, uinput_ff_erase, uinput_ff_upload, uinput_user_dev};
use std::{
    fs::{File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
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

pub struct VirtualXboxPad {
    file: File,
    previous: Option<VirtualPadState>,
    effects: [(u16, u16); 16],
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
        dev.ff_effects_max = 16;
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
            effects: [(0, 0); 16],
        })
    }
    pub fn update(&mut self, state: VirtualPadState) -> Result<(), String> {
        self.update_written(state).map(|_|())
    }
    /// true means a complete event batch was written, not merely deduplicated.
    pub(crate) fn update_written(&mut self, state: VirtualPadState) -> Result<bool, String> {
        if self.previous == Some(state) {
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
            if self
                .previous
                .is_none_or(|s| (s.buttons ^ state.buttons) & mask != 0)
            {
                emit(EV_KEY, key, i32::from(state.buttons & mask != 0));
            }
        }
        let old = self.previous.map(axis_values);
        for (i, v) in axis_values(state).into_iter().enumerate() {
            if old.is_none_or(|a| a[i] != v) {
                emit(EV_ABS, AXES[i], v);
            }
        }
        emit(0, 0, 0);
        self.previous = None; // A partial write requires a complete state refresh.
        write_records(&self.file, &events[..n]).map_err(|e| e.to_string())?;
        self.previous = Some(state);
        Ok(true)
    }
    /// Force-write a complete neutral state (all buttons released, all sticks and
    /// triggers centered/zeroed) to `/dev/uinput`, bypassing the delta cache so
    /// no button or axis stays stuck across suspend/resume boundaries.
    pub fn flush_neutral(&mut self) -> Result<(), String> {
        self.previous = None;
        self.update(VirtualPadState::default())
    }
    pub fn poll_rumble(&mut self) -> Option<(u16, u16)> {
        self.poll_rumble_checked().ok().flatten()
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
        for _ in 0..32 {
            let Some(ev) = self.read_feedback()? else { return Ok(None); };
            if let Some(motors) = self.handle_feedback(ev)? { return Ok(Some(motors)); }
        }
        Ok(None)
    }

    /// Discard old connection effects without forwarding them. A grace-window
    /// handle is reusable only after a bounded drain to an actual empty queue,
    /// not after an arbitrary prefix of queued feedback.
    pub(crate) fn reset_feedback(&mut self) -> Result<(), String> {
        self.effects.fill((0, 0));
        for _ in 0..128 {
            let Some(ev) = self.read_feedback()? else {
                self.effects.fill((0, 0));
                return Ok(());
            };
            let _ = self.handle_feedback(ev)?;
        }
        Err("virtual pad feedback queue did not drain".into())
    }

    fn handle_feedback(&mut self, ev: input_event) -> Result<Option<(u16, u16)>, String> {
        let fd = self.file.as_raw_fd();
        match (ev.type_, ev.code) {
            (EV_UINPUT, 1) => {
                let mut up: uinput_ff_upload = unsafe { std::mem::zeroed() };
                up.request_id = ev.value as u32;
                checked(unsafe { libc::ioctl(fd, _IOWR::<uinput_ff_upload>(U, 200), &raw mut up) })
                    .map_err(|e|e.to_string())?;
                up.retval = -libc::EINVAL;
                if up.effect.type_ == FF_RUMBLE
                    && let Some(entry) = self.effects.get_mut(up.effect.id as usize)
                {
                    // libc represents the kernel union as a suitably aligned integer array.
                    let effect = unsafe { &*up.effect.u.as_ptr().cast::<libc::ff_rumble_effect>() };
                    *entry = (effect.strong_magnitude, effect.weak_magnitude);
                    up.retval = 0;
                }
                checked(unsafe { libc::ioctl(fd, _IOW::<uinput_ff_upload>(U, 201), &raw const up) })
                    .map_err(|e|e.to_string())?;
            }
            (EV_UINPUT, 2) => {
                let mut erase: uinput_ff_erase = unsafe { std::mem::zeroed() };
                erase.request_id = ev.value as u32;
                checked(unsafe { libc::ioctl(fd, _IOWR::<uinput_ff_erase>(U, 202), &raw mut erase) })
                    .map_err(|e|e.to_string())?;
                erase.retval = if let Some(entry) = self.effects.get_mut(erase.effect_id as usize) {
                    *entry = (0, 0);
                    0
                } else { -libc::EINVAL };
                checked(unsafe { libc::ioctl(fd, _IOW::<uinput_ff_erase>(U, 203), &raw const erase) })
                    .map_err(|e|e.to_string())?;
            }
            (EV_FF, id) if (id as usize) < self.effects.len() => {
                return Ok(Some(if ev.value > 0 { self.effects[id as usize] } else { (0, 0) }));
            }
            _ => {}
        }
        Ok(None)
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
        unsafe { libc::ioctl(self.file.as_raw_fd(), _IO(U, 2)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
