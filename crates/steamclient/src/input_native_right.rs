//! Native Linux only. The host only publishes the physical pad's two calibrated
//! right axes and their already gated result. Do not invent other pad capabilities.
use super::InputActionDocument;
use crate::protocol::{Reply, Request};
use std::{
    io::Write,
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixStream},
    },
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[path = "native_right_mailbox.rs"]
mod mailbox;
#[path = "native_right_wire.rs"]
mod wire;
use mailbox::Feed;
struct Pipe {
    stop_stream: UnixStream,
    feed: Arc<Feed>,
    doc: InputActionDocument,
    epoch: u64,
    device: u32,
    reader_pid: u32,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        if self.reader_pid != std::process::id() {
            return;
        }
        self.feed.stop();
        // Wake a blocked worker immediately on a layout change, shutdown or replacement.
        let _ = self.stop_stream.shutdown(std::net::Shutdown::Both);
    }
}
static DEMAND: Mutex<Option<Instant>> = Mutex::new(None);
static PIPE: Mutex<Option<Pipe>> = Mutex::new(None);
pub(super) fn retire() {
    if let Ok(mut d) = DEMAND.lock() {
        *d = None;
    }
    if let Ok(mut p) = PIPE.lock() {
        *p = None;
    }
}
pub(super) fn handle(epoch: u64) -> u64 {
    (2u64 << 32) | epoch
} // distinct from native indexes and the Windows shared-slot handles
pub(super) fn prepare(doc: &InputActionDocument) {
    // Keep the existing 500 ms bootstrap cadence; a game with no recent supplemental poll does not reconnect.
    if !DEMAND
        .lock()
        .is_ok_and(|d| d.is_some_and(|at| at.elapsed() < Duration::from_millis(750)))
    {
        return;
    }
    if PIPE.lock().is_ok_and(|p| {
        p.as_ref().is_some_and(|p| {
            p.doc == *doc && p.reader_pid == std::process::id() && !p.feed.closed()
        })
    }) {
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
    let bound = Some(Duration::from_millis(20));
    if !wire::peer_is_host(&stream, host_pid)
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
    let Ok(stop_stream) = stream.try_clone() else {
        return;
    };
    let feed = Arc::new(Feed::default());
    let worker = feed.clone();
    // Only the background bootstrap creates/owns a socket reader; no SDK getter does I/O.
    if std::thread::Builder::new()
        .name("odin-right-read".into())
        .spawn(move || {
            worker.drive(&mut stream, (epoch, device));
            let _ = stream.shutdown(std::net::Shutdown::Both);
        })
        .is_err()
    {
        return;
    }
    if let Ok(mut p) = PIPE.lock() {
        *p = Some(Pipe {
            stop_stream,
            feed,
            doc: doc.clone(),
            epoch,
            device,
            reader_pid: std::process::id(),
        });
    } else {
        feed.stop();
        let _ = stop_stream.shutdown(std::net::Shutdown::Both);
    }
}
fn access<T>(
    doc: &InputActionDocument,
    expected: Option<(u64, u32)>,
    f: impl FnOnce(&Feed, (u64, u32)) -> Option<T>,
) -> Option<T> {
    if let Ok(mut d) = DEMAND.try_lock() {
        *d = Some(Instant::now());
    }
    let slot = PIPE.try_lock().ok()?;
    let p = slot.as_ref()?;
    let id = (p.epoch, p.device);
    if p.reader_pid != std::process::id() || p.doc != *doc || expected.is_some_and(|v| v != id) {
        return None;
    }
    f(&p.feed, id)
}
pub(super) fn seat(doc: &InputActionDocument) -> Option<(u64, u32)> {
    access(doc, None, |f, id| f.seat().then_some(id))
}
pub(super) fn query(doc: &InputActionDocument, expected: (u64, u32)) -> Option<[i16; 2]> {
    access(doc, Some(expected), |f, _| f.take()).map(|v| {
        if v.manual != [0, 0] {
            v.manual
        } else {
            v.output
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
