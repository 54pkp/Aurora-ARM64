//! Linux-only single-launch read-only socket. Never accepts another game's
//! process, another UID, arbitrary commands, other axes, or an active QA game.
use super::{Server, protocol::Reply, right_wire};
use std::{
    os::linux::net::SocketAddrExt,
    os::unix::net::{SocketAddr, UnixListener},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
struct Busy(Arc<AtomicBool>);
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
impl Server {
    pub(crate) fn note_native_read_launch(&self, token: &str, app: u32) {
        if let Ok(mut slots) = self.tokens.lock()
            && let Some(slot) = slots.get_mut(token).filter(|s| s.app_id == app)
        {
            slot.native_read_launch = true;
        }
    }
    pub(crate) fn open_native_right<F>(
        &self,
        token: &str,
        owner: u64,
        login: u64,
        app: u32,
        pid: u32,
        current: F,
    ) -> Option<Reply>
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        if pid <= 1
            || token.len() != 32
            || !token.bytes().all(|b| b.is_ascii_hexdigit())
            || !current()
        {
            return None;
        }
        let (epoch, device, _, _, _) = crate::pads::native_right_frame(owner, login, app, pid)?;
        let (mut lifetime, busy) = {
            let slots = self.tokens.lock().ok()?;
            let slot = slots
                .get(token)
                .filter(|s| s.native_read_launch && s.app_id == app)?;
            (slot.lifetime.subscribe(), slot.native_reading.clone())
        };
        if busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let busy = Busy(busy);
        // The abstract name is NON-secret; it does not contain the launch token.
        // Each accepted endpoint is single-use, lifetime bounded, and can only serve one verified game.
        let address = format!("aurora-odin-right-{}", super::os_random_hex(16));
        let addr = SocketAddr::from_abstract_name(address.as_bytes()).ok()?;
        let listener = UnixListener::bind_addr(&addr).ok()?;
        listener.set_nonblocking(true).ok()?;
        let listener = tokio::net::UnixListener::from_std(listener).ok()?;
        let token = token.to_owned();
        tokio::spawn(async move {
            let _busy = busy;
            let running = async {
                let until = tokio::time::Instant::now() + Duration::from_millis(425);
                let mut stream = loop {
                    let (s, _) = tokio::time::timeout_at(until, listener.accept())
                        .await
                        .ok()?
                        .ok()?;
                    let cred = s.peer_cred().ok()?;
                    if cred.pid().and_then(|n| u32::try_from(n).ok()) == Some(pid)
                        && cred.uid() == unsafe { libc::geteuid() }
                    {
                        break s;
                    }
                };
                drop(listener);
                let mut key = [0u8; 32];
                tokio::time::timeout_at(until, stream.read_exact(&mut key))
                    .await
                    .ok()?
                    .ok()?;
                if token.as_bytes() != key || !current() {
                    return None;
                }
                loop {
                    let request = tokio::time::timeout(Duration::from_secs(2), stream.read_u8())
                        .await
                        .ok()?
                        .ok()?;
                    let frame =
                        right_wire::make_response(request, (epoch, device), &current, || {
                            crate::pads::native_right_frame(owner, login, app, pid)
                        })?;
                    tokio::time::timeout(Duration::from_millis(4), stream.write_all(&frame))
                        .await
                        .ok()?
                        .ok()?;
                }
                #[allow(unreachable_code)]
                Some(())
            };
            tokio::select! {biased; _=lifetime.changed()=>{}, _=running=>{}}
        });
        Some(Reply::NativeRightEndpoint {
            address,
            host_pid: std::process::id(),
            epoch,
            device,
        })
    }
}
