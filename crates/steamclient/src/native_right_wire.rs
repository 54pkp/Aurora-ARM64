//! Fixed local read-only format. Nothing in this file authenticates a reader.
use std::time::Duration;
pub const FRAME: usize = 24;
pub const READ: u8 = 1;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Axes {
    pub epoch: u64,
    pub device: u32,
    pub manual: [i16; 2],
    pub output: [i16; 2],
    pub us: u32,
}
impl Axes {
    pub fn encode(self) -> [u8; FRAME] {
        let mut f = [0; FRAME];
        f[..8].copy_from_slice(&self.epoch.to_le_bytes());
        f[8..12].copy_from_slice(&self.device.to_le_bytes());
        for (i, v) in self.manual.into_iter().chain(self.output).enumerate() {
            f[12 + i * 2..14 + i * 2].copy_from_slice(&v.to_le_bytes());
        }
        f[20..].copy_from_slice(&self.us.to_le_bytes());
        f
    }
    pub fn decode(f: &[u8; FRAME], expected: (u64, u32), elapsed: Duration) -> Option<Self> {
        let epoch = u64::from_le_bytes(f[..8].try_into().ok()?);
        let device = u32::from_le_bytes(f[8..12].try_into().ok()?);
        let us = u32::from_le_bytes(f[20..].try_into().ok()?);
        if epoch == 0
            || device == 0
            || expected != (epoch, device)
            || !(1..=20_000).contains(&us)
            || elapsed >= Duration::from_micros(us.into())
        {
            return None;
        }
        let axis = |i: usize| i16::from_le_bytes([f[i], f[i + 1]]);
        let manual = [axis(12), axis(14)];
        let output = [axis(16), axis(18)];
        if manual != [0, 0] && manual != output {
            return None;
        }
        Some(Self {
            epoch,
            device,
            manual,
            output,
            us,
        })
    }
}
/// Select only one complete analog action in the confirmed document. Call
/// the actual consumer only after classification, never for another control.
pub fn selected<'a>(
    mut sources: impl Iterator<Item = (&'a str, &'a str, usize)>,
    read: impl FnOnce() -> Option<[i16; 2]>,
) -> Option<[i16; 2]> {
    if sources.next() != Some(("right_joystick", "joystick_move", 1)) || sources.next().is_some() {
        return None;
    }
    read()
}
pub fn make_response(
    request: u8,
    expected: (u64, u32),
    authorized: impl Fn() -> bool,
    sample: impl FnOnce() -> Option<(u64, u32, [i16; 2], [i16; 2], u32)>,
) -> Option<[u8; FRAME]> {
    if request != READ || !authorized() {
        return None;
    }
    let (epoch, device, manual, output, us) = sample()?;
    if expected != (epoch, device)
        || epoch == 0
        || device == 0
        || !(1..=20_000).contains(&us)
        || !authorized()
    {
        return None;
    }
    Some(
        Axes {
            epoch,
            device,
            manual,
            output: if manual != [0, 0] { manual } else { output },
            us,
        }
        .encode(),
    )
}
/// Exactly one reply for one request. The caller must set bounded stream I/O.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn read_one<S: std::io::Read + std::io::Write>(
    stream: &mut S,
    expected: (u64, u32),
) -> std::io::Result<(std::time::Instant, Axes)> {
    let start = std::time::Instant::now();
    stream.write_all(&[READ])?;
    let mut raw = [0; FRAME];
    stream.read_exact(&mut raw)?;
    let value = Axes::decode(&raw, expected, Duration::ZERO).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid native right frame",
        )
    })?;
    Ok((start, value))
}
#[cfg(target_os = "linux")]
#[repr(C)]
struct Ucred {
    pid: i32,
    uid: u32,
    gid: u32,
}
#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn geteuid() -> u32;
    fn getsockopt(
        fd: i32,
        level: i32,
        option: i32,
        value: *mut std::ffi::c_void,
        len: *mut u32,
    ) -> i32;
}
#[cfg(target_os = "linux")]
pub(super) fn peer_is_host(stream: &std::os::unix::net::UnixStream, expected: u32) -> bool {
    use std::os::fd::AsRawFd;
    let mut cred = Ucred {
        pid: -1,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<Ucred>() as u32;
    // Linux SOL_SOCKET/SO_PEERCRED, including supported arm64 and x86_64 guests.
    // SAFETY: a live borrowed fd, correctly sized aligned output and socklen_t.
    unsafe {
        getsockopt(stream.as_raw_fd(), 1, 17, (&raw mut cred).cast(), &mut len) == 0
            && len as usize == std::mem::size_of::<Ucred>()
            && expected > 1
            && u32::try_from(cred.pid).ok() == Some(expected)
            && cred.uid == geteuid()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_reader_end_to_end_release_focus_disconnect_and_replacement() {
        use std::cell::Cell;
        let get = |manual: [i16; 2],
                   aim: [i16; 2],
                   focus: bool,
                   connected: bool,
                   live_epoch: u64,
                   age_us: u64| {
            selected([("right_joystick", "joystick_move", 1)].into_iter(), || {
                let frame = make_response(
                    READ,
                    (4, 7),
                    || focus,
                    || connected.then_some((live_epoch, 7, manual, aim, 15_000)),
                )?;
                let x = Axes::decode(&frame, (4, 7), Duration::from_micros(age_us))?;
                Some(x.output)
            })
        };
        assert_eq!(
            get([222, -454], [900, 356], true, true, 4, 100),
            Some([222, -454])
        );
        assert_eq!(get([0, 0], [70, 95], true, true, 4, 100), Some([70, 95]));
        assert_eq!(get([0, 0], [70, 95], false, true, 4, 100), None);
        assert_eq!(get([0, 0], [70, 95], true, false, 4, 100), None);
        assert_eq!(get([0, 0], [70, 95], true, true, 5, 100), None);
        assert_eq!(get([0, 0], [70, 95], true, true, 4, 15_000), None);
        let calls = Cell::new(0);
        assert!(
            make_response(
                READ,
                (4, 7),
                || {
                    calls.set(calls.get() + 1);
                    calls.get() == 1
                },
                || Some((4, 7, [0, 0], [42, 24], 20_000))
            )
            .is_none()
        );
        for src in [
            vec![],
            vec![("left_joystick", "joystick_move", 1)],
            vec![("right_joystick", "joystick_camera", 1)],
            vec![("right_joystick", "joystick_move", 2)],
            vec![("right_joystick", "joystick_move", 1); 2],
        ] {
            assert!(
                selected(src.into_iter(), || panic!("unrelated action must not read")).is_none()
            );
        }
    }
    #[test]
    fn read_round_trip_identity_neutral_manual_and_loss() {
        let frame = Axes {
            epoch: 9,
            device: 7,
            manual: [0, 0],
            output: [-93, 78],
            us: 17_000,
        };
        assert_eq!(
            Axes::decode(&frame.encode(), (9, 7), Duration::from_millis(3)),
            Some(frame)
        );
        let manual = Axes {
            manual: [0, 42],
            output: [0, 42],
            ..frame
        };
        assert_eq!(
            Axes::decode(&manual.encode(), (9, 7), Duration::ZERO),
            Some(manual)
        );
        for invalid in [
            Axes {
                output: [45, 42],
                ..manual
            },
            Axes { us: 0, ..frame },
            Axes {
                us: 20_001,
                ..frame
            },
        ] {
            assert!(Axes::decode(&invalid.encode(), (9, 7), Duration::ZERO).is_none());
        }
        for wrong in [(10, 7), (9, 8), (0, 0)] {
            assert!(Axes::decode(&frame.encode(), wrong, Duration::ZERO).is_none());
        }
        assert!(Axes::decode(&frame.encode(), (9, 7), Duration::from_millis(17)).is_none());
        assert!(Axes::decode(&[0; FRAME], (9, 7), Duration::ZERO).is_none());
    }
}
