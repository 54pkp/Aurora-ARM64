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
        Request::UgcDownloadProgress { .. } => "UgcDownloadProgress",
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
        Request::CursorExchange(_) => "CursorExchange",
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

// The only cursor-sample producer is the managed Odin compositor. Reuse the
// issued launch's primary loopback port (never the overlay port, a hostname,
// a named pipe, or a new listener). Other launch types retain manual mapping.
pub(crate) struct CursorCarrier {
    issued: (String, String),
    address: std::net::SocketAddr,
}
impl CursorCarrier {
    pub(crate) fn new(issued: (String, String)) -> Option<Self> {
        if issued.1.len() != 32 || !issued.1.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let ports = issued.0.strip_prefix("tcp:127.0.0.1:")?;
        let port = |s: &str| {
            (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                .then(|| s.parse::<u16>().ok()).flatten().filter(|p| *p != 0)
        };
        let mut parts = ports.split('/');
        let main = port(parts.next()?)?;
        if parts.next().is_some_and(|s| port(s).is_none()) || parts.next().is_some() {
            return None;
        }
        Some(Self { issued, address: (std::net::Ipv4Addr::LOCALHOST, main).into() })
    }
    pub(crate) fn current(&self) -> bool { target().as_ref() == Some(&self.issued) }

    pub(crate) fn exchange(&self, q: &crate::protocol::CursorSetExchange, budget: Duration)
        -> Option<crate::protocol::CursorSetPolicy> {
        self.exchange_with(q, budget, std::process::id(), || self.current(), |address, left| {
            let stream = std::net::TcpStream::connect_timeout(&address, left).ok()?;
            stream.set_nonblocking(true).ok()?;
            Some(stream)
        }, Instant::now, std::thread::sleep)
    }

    fn exchange_with<S: Read + Write>(&self, q: &crate::protocol::CursorSetExchange,
        budget: Duration, pid: u32, mut current: impl FnMut() -> bool,
        connect: impl FnOnce(std::net::SocketAddr, Duration) -> Option<S>,
        mut now: impl FnMut() -> Instant, wait: impl FnMut(Duration),
    ) -> Option<crate::protocol::CursorSetPolicy> {
        let start = now();
        let deadline = start.checked_add(budget.min(Duration::from_millis(45)))?;
        if !current() || !q.valid() { return None; }
        let mut line = serde_json::to_vec(&Envelope {
            token: self.issued.1.clone(), pid, req: Request::CursorExchange(q.clone()),
        }).ok()?;
        line.push(b'\n');
        let left = deadline.checked_duration_since(now()).filter(|d| !d.is_zero())?;
        let mut stream = connect(self.address, left)?;
        let answer = cursor_frame(&mut stream, &line, deadline, &mut now, wait)?;
        (current() && answer.until(start, now()).is_some()).then_some(answer)
    }

}

// One original JSON envelope per connection. Bound the whole frame against
// one deadline: a slowly arriving prefix cannot renew the lease or the timeout.
fn cursor_frame<S: Read + Write>(
    stream: &mut S, line: &[u8], deadline: Instant,
    mut now: impl FnMut() -> Instant, mut wait: impl FnMut(Duration),
) -> Option<crate::protocol::CursorSetPolicy> {
    const LIMIT: usize = 1024;
    if line.is_empty() || line.len() > LIMIT { return None; }
    let (mut sent, mut used) = (0, 0);
    let mut buf = [0u8; LIMIT];
    loop {
        let left = deadline.checked_duration_since(now()).filter(|d| !d.is_zero())?;
        let writing = sent < line.len();
        let io = if writing { stream.write(&line[sent..]) }
                 else if used < LIMIT { stream.read(&mut buf[used..]) }
                 else { return None; };
        match io {
            Ok(0) => return None,
            Ok(n) if writing => sent += n,
            Ok(n) => {
                let begin = used;
                used += n;
                if let Some(pos) = buf[begin..used].iter().position(|c| *c == b'\n') {
                    if begin + pos + 1 != used || now() >= deadline { return None; }
                    return match serde_json::from_slice(&buf[..used-1]).ok()? {
                        Reply::CursorPolicy(p) => Some(p),
                        _ => None,
                    };
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock =>
                wait(left.min(Duration::from_millis(1))),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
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


#[cfg(test)]
mod m46j_cursor_wire {
    use super::*;
    use crate::protocol::{CursorSetExchange as Query, CursorSetPolicy as Policy};
    use std::{cell::{Cell, RefCell}, io::{Error, ErrorKind}, rc::Rc};
    fn q() -> Query { Query { instance: 7, revision: 2, digest: "a".repeat(64), device: 9,
        slot: 1, connection: 11, delivered: None } }
    fn p() -> Policy { Policy { serial: 8, visible: true, key: "Look".into(), remaining_ms: 38 } }
    fn line(r: Reply) -> Vec<u8> {
        let mut v = serde_json::to_vec(&r).unwrap(); v.push(b'\n'); v
    }
    struct Wire {
        output: Rc<RefCell<Vec<u8>>>, input: std::io::Cursor<Vec<u8>>, chunk: usize,
        closed: bool, stuck: bool, transient: bool,
    }
    impl Write for Wire {
        fn write(&mut self,b: &[u8]) -> std::io::Result<usize> {
            if std::mem::take(&mut self.transient) { return Err(Error::from(ErrorKind::Interrupted)); }
            let n = self.chunk.min(b.len()); self.output.borrow_mut().extend_from_slice(&b[..n]); Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    impl Read for Wire {
        fn read(&mut self,b: &mut [u8]) -> std::io::Result<usize> {
            if self.stuck { return Err(Error::from(ErrorKind::WouldBlock)); }
            if self.closed { return Err(Error::from(ErrorKind::BrokenPipe)); }
            let n = self.chunk.min(b.len()); self.input.read(&mut b[..n])
        }
    }
    fn wire(bytes: Vec<u8>) -> Wire { Wire { output:Default::default(), input:std::io::Cursor::new(bytes),
        chunk:3, closed:false, stuck:false, transient:true } }
    fn carrier() -> CursorCarrier { CursorCarrier::new(("tcp:127.0.0.1:123/456".into(),"aa".repeat(16))).unwrap() }

    #[test]
    fn m46j_request_and_policy_use_primary_issued_envelope_not_input_observation() {
        let mut query=q();query.delivered=Some(5); let io=wire(line(Reply::CursorPolicy(p())));
        let output=io.output.clone();let t=Instant::now();
        let answer=carrier().exchange_with(&query, Duration::from_secs(1), 77, ||true, |addr,left|{
            assert_eq!(addr.to_string(),"127.0.0.1:123");assert_eq!(left,Duration::from_millis(45));Some(io)
        },||t,|_|panic!()); assert_eq!(answer,Some(p()));
        let bytes=output.borrow(); assert!(bytes.ends_with(b"\n"));
        let e:Envelope=serde_json::from_slice(&bytes).unwrap();
        assert_eq!(e.token,"aa".repeat(16));assert_eq!(e.pid,77);
        assert!(matches!(e.req,Request::CursorExchange(x) if x==query));
    }
    #[test]
    fn m46j_carrier_requires_exact_pinned_local_odin_address_and_token() {
        for target in ["tcp:localhost:12","tcp:192.0.2.1:12","tcp:127.0.0.1:0","tcp:127.0.0.1:1/2/3",
            "tcp:127.0.0.1:1/","tcp:127.0.0.1:+8","tcp:127.0.0.1:65536",r"\\.\pipe\other"] {
            assert!(CursorCarrier::new((target.into(),"aa".repeat(16))).is_none());
        }
        for token in ["","example","0000000000000000000000000000000z"] {
            assert!(CursorCarrier::new(("tcp:127.0.0.1:123".into(),token.into())).is_none());
        }
        let t=Instant::now(); let mut bad=q();bad.connection=0;
        for (eligible,q) in [(true,bad),(false,q())] {
            assert!(carrier().exchange_with(&q,Duration::from_millis(45),77,||eligible,
                |_,_| -> Option<Wire> {panic!("must not connect")},||t,|_|panic!()).is_none());
        }
        let current=Cell::new(true);
        assert!(carrier().exchange_with(&q(),Duration::from_millis(45),77,|| current.replace(false),
            |_,_|Some(wire(line(Reply::CursorPolicy(p())))),||t,|_|panic!()).is_none());
    }
    #[test]
    fn m46j_truncated_oversize_unknown_wrong_variant_and_invalid_policy_fail_closed() {
        let mut malformed=p();malformed.remaining_ms=46;
        for bytes in [line(Reply::Ok),line(Reply::CursorPolicy(malformed)),b"{}\n".to_vec(),
            b"{\"t\":\"Future\"}\n".to_vec(),vec![b'a';1025],b"{".to_vec(),Vec::new()] {
            let t=Instant::now();assert!(carrier().exchange_with(&q(),Duration::from_millis(45),77,||true,
                |_,_|Some(wire(bytes)),||t,|_|panic!()).is_none());
        }
    }
    #[test]
    fn m46j_stuck_trickle_cancel_and_expired_serial_do_not_renew_deadline() {
        let t=Instant::now(); let limit=Duration::from_millis(45); let ticks=Cell::new(t);
        let mut stuck=wire(vec![]);stuck.stuck=true;
        assert!(carrier().exchange_with(&q(),limit,77,||true,|_,_|Some(stuck),||ticks.get(),
            |d|ticks.set(ticks.get()+d)).is_none());assert_eq!(ticks.get(),t+limit);
        let mut broken=wire(vec![]);broken.closed=true;
        assert!(carrier().exchange_with(&q(),limit,77,||true,|_,_|Some(broken),||t,|_|panic!()).is_none());
        let mut trickle=wire(line(Reply::CursorPolicy(p())));trickle.chunk=1; ticks.set(t);
        assert!(carrier().exchange_with(&q(),limit,77,||true,|_,_|Some(trickle),
            ||{let v=ticks.get();ticks.set(v+Duration::from_millis(1));v},|_|panic!()).is_none());
        let mut short=p(); short.remaining_ms=1; let connected=Cell::new(false);
        assert!(carrier().exchange_with(&q(),limit,77,||true,|_,_|{connected.set(true);Some(wire(line(Reply::CursorPolicy(short))))},
            ||if connected.get(){t+Duration::from_millis(1)}else{t},|_|panic!()).is_none());
    }
}
