//! Native Linux only. The host only publishes the physical pad's two calibrated
//! right axes and their already gated result. Do not invent other pad capabilities.
use super::InputActionDocument;
use crate::protocol::{Reply, Request};
use std::{
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixStream},
    },
    sync::Mutex,
    time::{Duration, Instant},
};
#[path = "native_right_wire.rs"]
mod wire;
struct Pipe {
    stream: UnixStream,
    doc: InputActionDocument,
    epoch: u64,
    device: u32,
    reader_pid: u32,
}
static PIPE: Mutex<Option<Pipe>> = Mutex::new(None);
pub(super) fn retire() {
    if let Ok(mut p) = PIPE.lock() {
        *p = None;
    }
}
pub(super) fn handle(epoch: u64) -> u64 {
    (2u64 << 32) | epoch
} // distinct from native indexes and the Windows shared-slot handles
#[repr(C)]
struct Ucred {
    pid: i32,
    uid: u32,
    gid: u32,
}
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
fn host(stream: &UnixStream, expected: u32) -> bool {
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
pub(super) fn prepare(doc: &InputActionDocument) {
    if PIPE
        .lock()
        .is_ok_and(|p| p.as_ref().is_some_and(|p| p.doc == *doc))
    {
        return;
    }
    let Some((bootstrap, token)) = crate::ipc::target() else {
        return;
    };
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    let Some(Reply::NativeRightEndpoint {
        address,
        host_pid,
        epoch,
        device,
    }) = crate::ipc::native_right_bootstrap(
        &bootstrap,
        &token,
        Request::NativeRightOpen {
            revision: doc.revision,
            instance: doc.instance,
            digest: doc.sha256.clone(),
        },
    )
    else {
        return;
    };
    let Some(suffix) = address.strip_prefix("aurora-odin-right-") else {
        return;
    };
    if suffix.len() != 32
        || !suffix.bytes().all(|b| b.is_ascii_hexdigit())
        || device == 0
        || epoch == 0
        || epoch > u32::MAX.into()
    {
        return;
    }
    let Some(addr) = SocketAddr::from_abstract_name(address.as_bytes()).ok() else {
        return;
    };
    let Ok(mut stream) = UnixStream::connect_addr(&addr) else {
        return;
    };
    let bound = Some(Duration::from_millis(2));
    if !host(&stream, host_pid)
        || stream.set_read_timeout(bound).is_err()
        || stream.set_write_timeout(bound).is_err()
        || stream.write_all(token.as_bytes()).is_err()
    {
        return;
    }
    // A replacement layout or shutdown during the bootstrap invalidates this pipe.
    let s = super::st();
    if s.stopped
        || s.action_document.as_ref() != Some(doc)
        || s.analog_document_digest.as_deref() != Some(doc.sha256.as_str())
    {
        return;
    }
    if let Ok(mut p) = PIPE.lock() {
        *p = Some(Pipe {
            stream,
            doc: doc.clone(),
            epoch,
            device,
            reader_pid: std::process::id(),
        });
    }
}
fn sample(p: &mut Pipe) -> Option<wire::Axes> {
    let t = Instant::now();
    p.stream.write_all(&[wire::READ]).ok()?;
    let mut frame = [0; wire::FRAME];
    p.stream.read_exact(&mut frame).ok()?;
    wire::Axes::decode(&frame, (p.epoch, p.device), t.elapsed())
}
fn fetch(doc: &InputActionDocument, expected: Option<(u64, u32)>) -> Option<wire::Axes> {
    let mut slot = PIPE.try_lock().ok()?;
    let p = slot.as_mut()?;
    if p.reader_pid != std::process::id() {
        *slot = None;
        return None;
    }
    if p.doc != *doc || expected.is_some_and(|v| v != (p.epoch, p.device)) {
        return None;
    }
    let value = sample(p);
    if value.is_none() {
        *slot = None;
    }
    value
}
pub(super) fn seat(doc: &InputActionDocument) -> Option<(u64, u32)> {
    fetch(doc, None).map(|x| (x.epoch, x.device))
}
pub(super) fn query(doc: &InputActionDocument, expected: (u64, u32)) -> Option<[i16; 2]> {
    fetch(doc, Some(expected)).map(|x| {
        if x.manual != [0, 0] {
            x.manual
        } else {
            x.output
        }
    })
}
pub(super) fn read_action<'a>(
    sources: impl Iterator<Item = (&'a str, &'a str, usize)>,
    read: impl FnOnce() -> Option<[i16; 2]>,
) -> Option<(i32, f32, f32)> {
    let [x, y] = wire::selected(sources, read)?;
    let (x, y) = super::stick_value(x, y, 0.0, true);
    Some((6, x, y))
}
