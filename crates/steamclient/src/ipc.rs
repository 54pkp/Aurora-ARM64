//! Client side of the pipe to Aurora: one connection per request.
//!
//! On Windows that's a named pipe. Games running with Proton on Linux get
//! `tcp:127.0.0.1:<port>` instead: Wine's named pipes stay inside Wine, but
//! its sockets are the host's, so the Linux app can listen on loopback.

use crate::protocol::{ENV_IPC, Envelope, Reply, Request};
use std::io::{BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

/// `(pipe path, token)` from the environment Aurora gave the game.
pub fn target() -> Option<(String, String)> {
    let v = std::env::var(ENV_IPC).ok()?;
    parse_target(&v)
}

fn parse_target(v: &str) -> Option<(String, String)> {
    let (pipe, token) = v.split_once('|')?;
    #[cfg(feature = "odin-standalone")]
    {
        // This is the exact endpoint format emitted by the Linux host. Never
        // try a named pipe, a remote host or a registry fallback on this build.
        let port = |s: &str| {
            !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
                && s.parse::<u16>().is_ok_and(|n| n != 0)
        };
        let ports = pipe.strip_prefix("tcp:127.0.0.1:")?;
        let (main, overlay) = ports.split_once('/').map_or((ports, None), |(a, b)| (a, Some(b)));
        if !port(main) || overlay.is_some_and(|s| !port(s))
            || token.len() != 32 || !token.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return None;
        }
    }
    (!pipe.is_empty() && !token.is_empty()).then(|| (pipe.to_string(), token.to_string()))
}

#[cfg(all(test, feature = "odin-standalone"))]
#[test]
fn odin_guest_accepts_only_the_host_loopback_format() {
    let token = "ab".repeat(16);
    for pipe in ["tcp:127.0.0.1:123", "tcp:127.0.0.1:123/456"] {
        assert_eq!(parse_target(&format!("{pipe}|{token}")), Some((pipe.into(), token.clone())));
    }
    for pipe in ["", "name", "tcp:example.invalid:123", "tcp:127.0.0.1:0",
                 "tcp:127.0.0.1:65536", "tcp:127.0.0.1:1/", "tcp:127.0.0.1:1/2/3",
                 "tcp:127.0.0.1:1/0", "tcp:127.0.0.1:1/+42"] {
        assert!(parse_target(&format!("{pipe}|{token}")).is_none());
    }
    for invalid in [String::new(), "x".repeat(32), "1".repeat(31), "1".repeat(33)] {
        assert!(parse_target(&format!("tcp:127.0.0.1:1|{invalid}")).is_none());
    }
    assert!(parse_target("tcp:127.0.0.1:1").is_none());
}

fn request_name(request: &Request) -> &'static str {
    match request {
        Request::Hello => "Hello",
        Request::UserStats { .. } => "UserStats",
        Request::StoreStats { .. } => "StoreStats",
        Request::AchievementsUnlocked { .. } => "AchievementsUnlocked",
        Request::RichPresence { .. } => "RichPresence",
        Request::CurrentPlayers => "CurrentPlayers",
        Request::AuthTicket { .. } => "AuthTicket",
        Request::AuthTicketWait { .. } => "AuthTicketWait",
        Request::CancelTicket { .. } => "CancelTicket",
        Request::BeginAuth { .. } => "BeginAuth",
        Request::EndAuth { .. } => "EndAuth",
        Request::EncryptedTicket { .. } => "EncryptedTicket",
        Request::Poll => "Poll",
        Request::LobbyCreate { .. } => "LobbyCreate",
        Request::LobbyJoin { .. } => "LobbyJoin",
        Request::LobbyLeave { .. } => "LobbyLeave",
        Request::LobbyList { .. } => "LobbyList",
        Request::LobbySetData { .. } => "LobbySetData",
        Request::LobbyRefresh { .. } => "LobbyRefresh",
        Request::LobbyChat { .. } => "LobbyChat",
        Request::LobbySetOwner { .. } => "LobbySetOwner",
        Request::LobbyInvite { .. } => "LobbyInvite",
        Request::Signal { .. } => "Signal",
        Request::LbFind { .. } => "LbFind",
        Request::LbEntries { .. } => "LbEntries",
        Request::LbUpload { .. } => "LbUpload",
        Request::GlobalPercentages => "GlobalPercentages",
        Request::Avatar { .. } => "Avatar",
        Request::Http { .. } => "Http",
        Request::UgcQuery(..) => "UgcQuery",
        Request::UgcSubscribed => "UgcSubscribed",
        Request::UgcSubscribe { .. } => "UgcSubscribe",
        Request::UgcVote { .. } => "UgcVote",
        Request::UgcGetVote { .. } => "UgcGetVote",
        Request::UgcDownload { .. } => "UgcDownload",
        Request::UgcCreateItem { .. } => "UgcCreateItem",
        Request::UgcUpdateItem(..) => "UgcUpdateItem",
        Request::UgcDeleteItem { .. } => "UgcDeleteItem",
        Request::Inventory(..) => "Inventory",
        Request::ItemDefs => "ItemDefs",
        Request::PromoItems => "PromoItems",
        Request::ServerList { .. } => "ServerList",
        Request::FavoriteServers { .. } => "FavoriteServers",
        Request::FavoriteServerAdd(..) => "FavoriteServerAdd",
        Request::FavoriteServerRemove { .. } => "FavoriteServerRemove",
        Request::FriendServers { .. } => "FriendServers",
        Request::PlayedWith { .. } => "PlayedWith",
        Request::InputConfig => "InputConfig",
        Request::InputLayout { .. } => "InputLayout",
        Request::InputLayoutApplied { .. } => "InputLayoutApplied",
        Request::InputActionContext { .. } => "InputActionContext",
        Request::InputActionObserved(..) => "InputActionObserved",
        Request::NativeRightOpen {..} => "NativeRightOpen",
        Request::Overlay { .. } => "Overlay",
        Request::TextInputOpen { .. } => "TextInputOpen",
        Request::TextInputDismiss { .. } => "TextInputDismiss",
        Request::SteamDrm => "SteamDrm",
        Request::GameInvite { .. } => "GameInvite",
        Request::NetworkingCert { .. } => "NetworkingCert",
        Request::Rendezvous { .. } => "Rendezvous",
    }
}

/// Send one request and wait for the answer. `None` if Aurora can't be
/// reached (closed, signed out) or answered nonsense.
pub fn request(req: Request) -> Option<Reply> {
    let (pipe, token) = target()?;
    let what = request_name(&req);
    let started = Instant::now();
    if let Some(addr) = pipe.strip_prefix("tcp:") {
        let addr = crate::overlay::wire::ipc_addr(addr);
        let stream = match std::net::TcpStream::connect(addr) {
            Ok(s) => s,
            Err(e) => {
                crate::logfile::debug_ipc(format_args!("ipc: can't connect to {addr} for {what}: {e}"));
                return None;
            }
        };
        let timeout = Some(Duration::from_secs(match req {
            Request::UgcDownload { .. } => 3600,
            Request::Http { timeout_ms, .. } => 30 + u64::from(timeout_ms).div_ceil(1000),
            _ => 60,
        }));
        stream.set_read_timeout(timeout).ok()?;
        stream.set_write_timeout(timeout).ok()?;
        let _ = stream.set_nodelay(true);
        return exchange(&stream, token, req, what, started);
    }
    // The server makes a new pipe instance after each connection; a busy
    // pipe just means another request is being accepted right now.
    let file = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&pipe) {
            Ok(f) => break f,
            Err(e) if started.elapsed() < Duration::from_secs(3) && matches!(e.raw_os_error(), Some(231) | Some(2)) => {
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => {
                crate::logfile::debug_ipc(format_args!("ipc: can't open {pipe} for {what}: {e}"));
                return None;
            }
        }
    };
    exchange(&file, token, req, what, started)
}

/// This optional endpoint is only bootstrapped on the *same* concrete managed
/// loopback target. Never reread an address/token pair after validating it.
#[cfg(target_os="linux")]
pub(crate) fn native_right_bootstrap(bootstrap:&str,token:&str,req:Request)->Option<Reply>{
    if !matches!(&req,Request::NativeRightOpen{..}) || token.len()!=32 || !token.bytes().all(|b|b.is_ascii_hexdigit()){return None;}
    let ports=bootstrap.strip_prefix("tcp:127.0.0.1:")?;
    let port=|s:&str|(!s.is_empty() && s.bytes().all(|b|b.is_ascii_digit())).then(||s.parse::<u16>().ok()).flatten().filter(|n|*n!=0);
    let mut xs=ports.split('/');let main=port(xs.next()?)?;
    if xs.next().is_some_and(|s|port(s).is_none()) || xs.next().is_some(){return None;}
    let address=std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST,main));
    let limit=Duration::from_millis(100);let t=Instant::now();
    let stream=std::net::TcpStream::connect_timeout(&address,limit).ok()?;
    stream.set_read_timeout(Some(limit)).ok()?;stream.set_write_timeout(Some(limit)).ok()?;
    exchange(&stream,token.to_owned(),req,"NativeRightOpen",t)
}

const MAX_IPC_REPLY: u64 = 64 << 20;

/// Write the request line, read the reply line.
fn exchange<S>(conn: S, token: String, req: Request, what: &str, started: Instant) -> Option<Reply>
where
    S: Read + Write + Copy,
{
    let env = Envelope { token, pid: std::process::id(), req };
    let mut line = serde_json::to_string(&env).ok()?;
    line.push('\n');
    let mut w = conn;
    if let Err(e) = w.write_all(line.as_bytes()).and_then(|_| w.flush()) {
        crate::logfile::debug_ipc(format_args!("ipc: {what} write failed: {e}"));
        return None;
    }
    let mut reply = String::new();
    if let Err(e) = BufReader::new(conn.take(MAX_IPC_REPLY)).read_line(&mut reply) {
        crate::logfile::debug_ipc(format_args!("ipc: {what} read failed: {e}"));
        return None;
    }
    if !reply.ends_with('\n') {
        crate::logfile::debug_ipc(format_args!("ipc: {what} reply truncated or exceeded 64 MiB limit"));
        return None;
    }
    let parsed = serde_json::from_str::<Reply>(reply.trim());
    crate::logfile::debug_ipc(format_args!(
        "ipc: {what} ({} req bytes) -> {} reply bytes in {} ms (ok={})",
        line.len(),
        reply.len(),
        started.elapsed().as_millis(),
        parsed.is_ok()
    ));
    parsed.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FloodPipe {
        read_bytes: AtomicUsize,
        limit: usize,
    }

    impl std::io::Read for &FloodPipe {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let cur = self.read_bytes.load(Ordering::Relaxed);
            if cur >= self.limit {
                return Ok(0);
            }
            let n = buf.len().min(self.limit - cur);
            buf[..n].fill(b'a');
            self.read_bytes.fetch_add(n, Ordering::Relaxed);
            Ok(n)
        }
    }

    impl Write for &FloodPipe {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn exchange_bounds_reply_at_64_mib() {
        let pipe = FloodPipe { read_bytes: AtomicUsize::new(0), limit: 68 << 20 };
        let got = exchange(&pipe, "tok".into(), Request::Poll, "Poll", Instant::now());
        assert!(got.is_none());
        let read = pipe.read_bytes.load(Ordering::Relaxed);
        assert!(read <= (64 << 20) + 16 * 1024, "read_line was not bounded at 64 MiB: read {read} bytes");
    }
}
