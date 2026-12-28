//! What all SteamNetworkingSockets connections in the game share: one UDP
//! socket for ICE, our public address (STUN), the Valve-signed certificate,
//! and the queue of rendezvous signals going out through Aurora.

use super::conn::Io;
use super::crypto::LocalCert;
use super::ice::{self, Candidate, Kind, Stun};
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// STUN servers for our public address (Valve's first, like Steam).
const STUN_SERVERS: [&str; 3] = ["stun.steampowered.com:3478", "stun.l.google.com:19302", "stun.cloudflare.com:3478"];

/// High-level direct admission, not a transport or handshake permission.
/// Bind each existing route and queued outbound signal to its authorized
/// managed app/account/session generation. Every effect checks this again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirectRoute {
    scope: (u32,u64,u64),
    peer: u64,
}
impl DirectRoute {
    pub(crate) fn admit(me:u64,peer:u64)->Option<Self> {
        let scope=crate::state::direct_peer_scope(me,peer)?;
        Self::from_scope(me,peer,scope)
    }
    fn from_scope(me:u64,peer:u64,scope:(u32,u64,u64))->Option<Self> {
        (scope.0!=0 && scope.1==me && me!=0 && scope.2!=0
            && peer!=0 && peer!=me).then_some(Self{scope,peer})
    }
    pub(crate) fn belongs_to(self,me:u64,peer:u64)->bool {
        self.scope.1==me && self.peer==peer
    }
    fn matches_scope(self,observed:Option<(u32,u64,u64)>)->bool {
        observed==Some(self.scope)
    }
    pub(crate) fn permitted(self)->bool {
        self.matches_scope(crate::state::direct_peer_scope(self.scope.1,self.peer))
    }
}
pub(crate) type PendingSignal=(DirectRoute,Vec<u8>);

pub struct Engine {
    pub sock: Option<Arc<UdpSocket>>,
    host: Vec<SocketAddr>,
    srflx: Option<SocketAddr>,
    /// STUN server addresses, looked up on a thread of their own (DNS can
    /// be slow, and the network state is locked while we poll).
    stun_servers: Arc<Mutex<Vec<SocketAddr>>>,
    stun_txid: Option<[u8; 12]>,
    /// Where the last request went (and, once one answers, where they keep going).
    stun_to: Option<SocketAddr>,
    stun_sent: Option<Instant>,
    stun_tries: u32,
}

impl Engine {
    pub fn start() -> Engine {
        let sock = UdpSocket::bind("0.0.0.0:0").ok().map(Arc::new);
        let port = sock.as_ref().and_then(|s| s.local_addr().ok()).map(|a| a.port()).unwrap_or(0);
        let host = local_ips().into_iter().map(|ip| SocketAddr::new(ip.into(), port)).collect::<Vec<_>>();
        crate::log!("gns: UDP port {port}, host addresses {host:?}");
        let stun_servers = Arc::new(Mutex::new(Vec::new()));
        let found = stun_servers.clone();
        std::thread::spawn(move || {
            for name in STUN_SERVERS {
                if let Some(a) = name.to_socket_addrs().ok().and_then(|mut a| a.find(|a| a.is_ipv4())) {
                    found.lock().unwrap_or_else(|e| e.into_inner()).push(a);
                }
            }
        });
        Engine { sock, host, srflx: None, stun_servers, stun_txid: None, stun_to: None, stun_sent: None, stun_tries: 0 }
    }

    pub fn port(&self) -> u16 {
        self.sock.as_ref().and_then(|s| s.local_addr().ok()).map(|a| a.port()).unwrap_or(0)
    }

    pub fn candidates(&self) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = self.host.iter().map(|a| Candidate::new(*a, Kind::Host)).collect();
        if let Some(s) = self.srflx.filter(|s| !self.host.contains(s)) {
            out.push(Candidate::new(s, Kind::Srflx));
        }
        out
    }

    /// Ask a STUN server for our public address (and refresh it now and then).
    pub fn poll_stun(&mut self, now: Instant) {
        let Some(sock) = &self.sock else { return };
        let gap = if self.srflx.is_some() { Duration::from_secs(25) } else if self.stun_tries < 6 { Duration::from_millis(700) } else { Duration::from_secs(10) };
        if self.stun_sent.is_some_and(|t| now.duration_since(t) < gap) {
            return;
        }
        // The first server that answers keeps being used; while none has,
        // move to the next one every three tries.
        let server = match (self.srflx, self.stun_to) {
            (Some(_), Some(to)) => to,
            _ => {
                let list = self.stun_servers.lock().unwrap_or_else(|e| e.into_inner());
                if list.is_empty() {
                    return;
                }
                list[(self.stun_tries as usize / 3) % list.len()]
            }
        };
        self.stun_to = Some(server);
        let m = ice::server_request();
        self.stun_txid = Some(m.txid);
        let _ = sock.send_to(&m.encode(None), server);
        self.stun_sent = Some(now);
        self.stun_tries += 1;
    }

    /// A STUN server's answer? (Ours: takes it.)
    pub fn on_stun(&mut self, m: &Stun) -> bool {
        if self.stun_txid != Some(m.txid) {
            return false;
        }
        if let Some(a) = ice::mapped_address(m) {
            if self.srflx != Some(a) {
                crate::log!("gns: public address {a}");
            }
            self.srflx = Some(a);
        }
        true
    }

    pub(crate) fn io<'a>(&'a self, route:DirectRoute, out: &'a mut Vec<PendingSignal>) -> EngineIo<'a> {
        EngineIo { e: self, route, signals: out }
    }
}

/// The connections' view of the engine while the network state is locked:
/// datagrams go out right away, signals are collected and sent afterwards.
pub struct EngineIo<'a> {
    e: &'a Engine,
    route: DirectRoute,
    signals: &'a mut Vec<PendingSignal>,
}

impl Io for EngineIo<'_> {
    fn udp(&mut self, to: SocketAddr, data: &[u8]) {
        if self.route.permitted() && let Some(s) = &self.e.sock {
            let _ = s.send_to(data, to);
        }
    }
    fn signal(&mut self, peer: u64, data: Vec<u8>) {
        if peer==self.route.peer && self.route.permitted() {
            self.signals.push((self.route,data));
        }
    }
    fn candidates(&self) -> Vec<Candidate> {
        if self.route.permitted() {self.e.candidates()} else {Vec::new()}
    }
    fn unix_time(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
    }
}

/// This PC's IPv4 addresses (the one used for the internet first).
fn local_ips() -> Vec<std::net::Ipv4Addr> {
    let mut out = Vec::new();
    if let Ok(s) = UdpSocket::bind("0.0.0.0:0")
        && s.connect("8.8.8.8:53").is_ok()
        && let Ok(SocketAddr::V4(a)) = s.local_addr()
    {
        out.push(*a.ip());
    }
    out
}

// ------------------------------------------------------------- signals

static SIGNALS: OnceLock<Mutex<Sender<PendingSignal>>> = OnceLock::new();

/// Send rendezvous signals through Aurora, in order, off the caller's thread.
pub(crate) fn send_signals(list: Vec<PendingSignal>) {
    if list.is_empty() {
        return;
    }
    let tx = SIGNALS.get_or_init(|| {
        let (tx, rx) = channel::<PendingSignal>();
        std::thread::spawn(move || {
            while let Ok((route, data)) = rx.recv() {
                // The old signal may have waited behind a previous IPC
                // request. Never disclose its candidates in a new session.
                if route.permitted() {
                    let _ = crate::ipc::request(crate::protocol::Request::Rendezvous { to:route.peer, data });
                }
            }
        });
        Mutex::new(tx)
    });
    let tx = tx.lock().unwrap_or_else(|e| e.into_inner());
    for s in list {
        if s.0.permitted() { let _ = tx.send(s); }
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    #[test]
    fn w50_direct_route_stamp_requires_exact_owner_peer_and_generation() {
        let route=DirectRoute::from_scope(11,22,(480,11,9)).unwrap();
        assert!(route.belongs_to(11,22));
        assert!(!route.belongs_to(11,23));
        assert!(!route.belongs_to(12,22));
        assert!(route.matches_scope(Some((480,11,9))));
        for stale in [None,Some((481,11,9)),Some((480,12,9)),Some((480,11,10))] {
            assert!(!route.matches_scope(stale));
        }
        for invalid in [(0,11,9),(480,12,9),(480,11,0)] {
            assert!(DirectRoute::from_scope(11,22,invalid).is_none());
        }
        assert!(DirectRoute::from_scope(11,11,(480,11,9)).is_none());
        assert!(DirectRoute::from_scope(11,0,(480,11,9)).is_none());
    }
}

// --------------------------------------------------------- certificate

struct CertSlot {
    cert: Mutex<Option<Arc<LocalCert>>>,
    ready: Condvar,
    started: Mutex<bool>,
}

static CERT: OnceLock<CertSlot> = OnceLock::new();

fn slot() -> &'static CertSlot {
    CERT.get_or_init(|| CertSlot { cert: Mutex::new(None), ready: Condvar::new(), started: Mutex::new(false) })
}

/// Start getting our certificate from Steam (once).
pub fn fetch_cert(me: u64, app_id: u32) {
    let s = slot();
    {
        let mut started = s.started.lock().unwrap_or_else(|e| e.into_inner());
        if *started {
            return;
        }
        *started = true;
    }
    std::thread::spawn(move || {
        let key = LocalCert::new_key();
        let public_key = key.verifying_key().to_bytes().to_vec();
        let started = Instant::now();
        let cert = match crate::ipc::request(crate::protocol::Request::NetworkingCert { public_key }) {
            Some(crate::protocol::Reply::NetworkingCert { cert, ca_key_id, ca_signature }) => {
                let c = LocalCert::signed(key, cert, ca_key_id, ca_signature);
                let parsed = prost::Message::decode(c.cert_bytes()).ok().map(|x: super::msg::Cert| (super::crypto::cert_steam_id(&x), x.app_ids.clone(), x.time_expiry));
                crate::log!("gns: Steam signed our networking cert in {} ms (CA {}, {:?})", started.elapsed().as_millis(), ca_key_id, parsed);
                c
            }
            other => {
                crate::log!("gns: no signed cert ({other:?}); using an unsigned one (only Aurora players accept it)");
                LocalCert::unsigned(key, me, app_id)
            }
        };
        *s.cert.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(cert));
        s.ready.notify_all();
    });
}

/// Our certificate, waiting up to `wait` for Steam's answer.
pub fn cert(me: u64, app_id: u32, wait: Duration) -> Arc<LocalCert> {
    fetch_cert(me, app_id);
    let s = slot();
    let g = s.cert.lock().unwrap_or_else(|e| e.into_inner());
    let (g, _) = s.ready.wait_timeout_while(g, wait, |c| c.is_none()).unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some(c) => c.clone(),
        None => Arc::new(LocalCert::unsigned(LocalCert::new_key(), me, app_id)),
    }
}

pub fn cert_ready() -> Option<Arc<LocalCert>> {
    slot().cert.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
