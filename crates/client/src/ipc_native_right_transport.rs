//! This is the production read loop. Tests substitute only the scoped sample source
//! and its current-layout predicate, never peer credentials or the real socket.
use super::right_wire;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
pub(super) async fn serve(
    listener: tokio::net::UnixListener,
    pid: u32,
    token: String,
    (epoch, device): (u64, u32),
    mut lifetime: tokio::sync::watch::Receiver<()>,
    current: impl Fn() -> bool,
    sample: impl Fn() -> Option<(u64, u32, [i16; 2], [i16; 2], u32)>,
) {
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
            let frame = right_wire::make_response(request, (epoch, device), &current, &sample)?;
            tokio::time::timeout(Duration::from_millis(4), stream.write_all(&frame))
                .await
                .ok()?
                .ok()?;
        }
        #[allow(unreachable_code)]
        Some(())
    };
    tokio::select! {biased; _=lifetime.changed()=>{}, _=running=>{}}
}

#[cfg(test)]
use super::right_wire as wire;
#[cfg(test)]
#[path = "../../steamclient/src/native_right_mailbox.rs"]
mod fixture_mailbox;
#[cfg(test)]
#[path = "ipc_native_right_linux_tests.rs"]
mod tests;
