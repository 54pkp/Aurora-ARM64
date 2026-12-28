//! ISteamNetworking (SendP2PPacket / ReadP2PPacket).
//!
//! Players on Valve's official client are reached with the protocol their
//! client uses for this API, libjingle 0.4.0 (see [`crate::jingle`]). When
//! the game first sends to someone we offer both: our own signal and
//! libjingle candidates. A Aurora player answers our signal; an
//! official client answers with candidates of its own. Between two
//! Aurora players it works like this:
//!
//! 1. Each side opens one UDP socket and learns its addresses: LAN
//!    addresses, and the public one from a STUN server.
//! 2. They exchange addresses and a random session token through Steam
//!    (a lobby message addressed to that player when both are in the same
//!    lobby, and Steam's `ClientP2PConnectionInfo`), so only someone Steam
//!    vouches for knows the token.
//! 3. Both sides send PINGs to every address of the other (UDP hole
//!    punching) until one answers; then packets flow directly.
//! 4. "Reliable" send types get sequence numbers, acks, retransmission,
//!    in-order delivery and fragmentation; "unreliable" ones go as is.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::ifaces::{This, put, slice};
use crate::protocol::Request;
use crate::state::{Bytes, lock};
mod privacy;
use privacy::{Scope, Ticket, Tickets};
use crate::vt::Fp;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    match name {
        "SendP2PPacket" => f!(send_p2p),
        "IsP2PPacketAvailable" => f!(available),
        "ReadP2PPacket" => f!(read_p2p),
        "AcceptP2PSessionWithUser" => f!(accept),
        "CloseP2PSessionWithUser" => f!(close),
        "CloseP2PChannelWithUser" => f!(close_channel),
        "GetP2PSessionState" => f!(session_state),
        "AllowP2PPacketRelay" => f!(allow_relay),
        _ => None,
    }
}

const P2P_SESSION_REQUEST: i32 = 1202;
const P2P_SESSION_CONNECT_FAIL: i32 = 1203;

const MAGIC: &[u8; 4] = b"SIRU";
const SIGNAL_MAGIC: &[u8; 4] = b"SIR1";
const PING: u8 = 1;
const PONG: u8 = 2;
const UNRELIABLE: u8 = 3;
const RELIABLE: u8 = 4;
const ACK: u8 = 5;
const HEADER: usize = 4 + 1 + 8 + 8 + 8;
/// Payload per UDP datagram (keeps packets under common MTUs).
const CHUNK: usize = 1100;
/// Steam's limits: 1200 bytes unreliable, 1 MB reliable.
const MAX_UNRELIABLE: usize = 1200;
const MAX_RELIABLE: usize = 1024 * 1024;
const MAX_CHANNELS: usize = 64;
const MAX_EARLY: usize = 512;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// A Aurora player answers our signal through Steam within about a
/// second, an official client with libjingle candidates once its game
/// accepted the session. Neither after this long: fail the session like
/// Steam does, so the game shows its own "couldn't connect".
const NO_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// PINGs go every 2 s; this long without an answer means the link is gone.
const LINK_TIMEOUT: Duration = Duration::from_secs(20);

/// What a game asked for in SendP2PPacket's EP2PSend.
fn reliable(send_type: i32) -> bool {
    send_type == 2 || send_type == 3
}

#[derive(Default)]
struct Channel {
    next_seq: u32,
    /// Sent, not acked: seq -> (datagram, last sent, tries).
    unacked: BTreeMap<u32, (Vec<u8>, Instant, u32)>,
    expect: u32,
    early: BTreeMap<u32, (u16, u16, Vec<u8>)>,
    assembling: Vec<u8>,
    oversized: bool,
}

struct Peer {
    receive_token: u64,
    token: u64,
    candidates: Vec<SocketAddr>,
    addr: Option<SocketAddr>,
    since: Instant,
    last_ping: Instant,
    last_heard: Option<Instant>,
    /// Packets waiting for the connection: (channel, reliable, data).
    waiting: VecDeque<(i32, bool, Vec<u8>)>,
    channels: HashMap<i32, Channel>,
    failed: bool,
    announced: bool,
    /// Their signal (or a packet) reached us: they run Aurora.
    answered: bool,
    /// Round trip of the last answered PING.
    rtt: Option<Duration>,
    /// They're on the official client: packets go through [`crate::jingle`].
    official: bool,
}

impl Peer {
    fn new() -> Self {
        let now = Instant::now();
        Peer { receive_token: rand::random::<u64>() | 1, token: 0, candidates: Vec::new(), addr: None, since: now, last_ping: now - Duration::from_secs(1), last_heard: None, waiting: VecDeque::new(), channels: HashMap::new(), failed: false, announced: false, answered: false, rtt: None, official: false }
    }

    fn expire(&mut self) {
        self.failed = true;
        self.addr = None;
        self.token = 0;
        self.waiting.clear();
        self.channels.clear(); // includes early, assembling and unacked
        self.last_heard = None;
        self.official = false;
    }

    fn reopen(&mut self) {
        // Reuse no transport state, including the old receive capability.
        let old = self.receive_token;
        loop {
            *self = Self::new();
            if self.receive_token != old { break; }
        }
    }

    fn accepts(&self, token: u64) -> bool {
        !self.failed && self.token != 0 && token == self.receive_token
    }

    fn timed_out(&self, now: Instant) -> bool {
        if self.failed || self.official { return false; }
        if self.addr.is_some() {
            self.last_heard.is_some_and(|t| now.saturating_duration_since(t) > LINK_TIMEOUT)
        } else {
            let waited = now.saturating_duration_since(self.since);
            waited > CONNECT_TIMEOUT || (!self.answered && waited > NO_ANSWER_TIMEOUT)
        }
    }
}

struct RelayPolicy {
    enabled: bool,
    // Track advertised relay addresses so disabling relays also gates
    // previously negotiated candidates, not just future advertisements.
    advertised: HashMap<u64, HashSet<SocketAddr>>,
}

impl RelayPolicy {
    fn permits(&self, peer: u64, addr: SocketAddr) -> bool {
        self.enabled || !self.advertised.get(&peer).is_some_and(|set| set.contains(&addr))
    }
}

/// Things the endpoint needs from outside (Steam signalling, callbacks), so
/// tests can run two endpoints without Steam.
pub trait Outside: Send + Sync {
    fn direct_peer_scope(&self, me: u64, peer: u64) -> Option<Scope>;
    fn signal(&self, to: u64, payload: Vec<u8>, ticket: Ticket);
    /// A libjingle candidate for an official client (no lobby message).
    fn signal_official(&self, to: u64, payload: Vec<u8>, ticket: Ticket) {
        self.signal(to, payload, ticket)
    }
    fn session_request(&self, from: u64);
    fn connect_failed(&self, to: u64);
    /// Channels another module handles (networking sockets / messages):
    /// true if consumed, so they don't reach ISteamNetworking.
    fn route(&self, _from: u64, _channel: i32, _data: &[u8]) -> bool {
        false
    }
}

pub struct Endpoint {
    me: u64,
    socket: UdpSocket,
    public: Mutex<Option<SocketAddr>>,
    peers: Mutex<HashMap<u64, Peer>>,
    privacy: Mutex<Tickets>,
    inbox: Mutex<HashMap<i32, crate::recv_queue::Queue<(u64, Ticket, Vec<u8>)>>>,
    outside: Box<dyn Outside>,
    /// Sessions with official clients, and each one's own UDP socket.
    jingle: Mutex<crate::jingle::Jingle>,
    jsock: Mutex<HashMap<u64, Arc<UdpSocket>>>,
    stun: bool,
    relay: Mutex<RelayPolicy>,
    stun_server: Mutex<Option<SocketAddr>>,
}

fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.write_u32(std::process::id());
    h.finish() | 1
}

impl Endpoint {
    pub fn start(me: u64, outside: Box<dyn Outside>, stun: bool) -> std::io::Result<Arc<Endpoint>> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_read_timeout(Some(Duration::from_millis(50)))?;
        let ep = Arc::new(Endpoint {
            me,
            socket,
            public: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            privacy: Mutex::new(Tickets::default()),
            inbox: Mutex::new(HashMap::new()),
            outside,
            jingle: Mutex::new(crate::jingle::Jingle::new()),
            jsock: Mutex::new(HashMap::new()),
            stun,
            relay: Mutex::new(RelayPolicy { enabled: true, advertised: HashMap::new() }),
            stun_server: Mutex::new(None),
        });
        let e = ep.clone();
        std::thread::spawn(move || e.run(stun));
        Ok(ep)
    }

    fn current_scope(&self, peer: u64) -> Option<Scope> {
        if self.me == 0 || peer == 0 || self.me == peer { return None; }
        self.outside.direct_peer_scope(self.me, peer)
            .filter(|(_, owner, _)| *owner == self.me)
    }

    fn ticket_valid(&self, peer: u64, ticket: &Ticket) -> bool {
        ticket.valid_for(peer, self.current_scope(peer))
    }

    fn ticket(&self, peer: u64) -> Option<Ticket> {
        let ticket = self.privacy.lock().unwrap().ticket(peer)?;
        self.ticket_valid(peer, &ticket).then_some(ticket)
    }

    // Admission alone can mint a ticket. A late datagram, retry or queued
    // output must never create a replacement after privacy revocation.
    fn admit_peer(&self, peer: u64) -> Option<Ticket> {
        let current = self.current_scope(peer);
        if let Some(scope) = current {
            if let Some(t) = self.privacy.lock().unwrap().admit(peer, scope) {
                return self.ticket_valid(peer, &t).then_some(t);
            }
        }
        self.retire_privacy(peer);
        let scope = self.current_scope(peer)?;
        let t = self.privacy.lock().unwrap().admit(peer, scope)?;
        self.ticket_valid(peer, &t).then_some(t)
    }

    fn retire_privacy(&self, peer: u64) {
        // Mark the ticket revoked before touching transport locks, and block
        // fresh admission until the old queues/sockets have been retired.
        if !self.privacy.lock().unwrap().begin_retire(peer) { return; }
        if let Some(p) = self.peers.lock().unwrap().get_mut(&peer) {
            p.expire();
            p.candidates.clear();
            p.answered = false;
        }
        {
            let mut j = self.jingle.lock().unwrap();
            j.forget(peer); // no close datagram on a forbidden direct route
            privacy::discard_peer_output(&mut j.out, peer);
        }
        self.jsock.lock().unwrap().remove(&peer);
        self.relay.lock().unwrap().advertised.remove(&peer);
        // Inbound receipt tickets are already revoked, and available/read
        // discard invalid entries in order. Don't drain/recharge other
        // peers' shared accounting queue just to remove one owner.
        self.privacy.lock().unwrap().finish_retire(peer);
    }

    fn retire_disallowed(&self) {
        let peers = self.privacy.lock().unwrap().peers();
        for peer in peers {
            if self.ticket(peer).is_none() { self.retire_privacy(peer); }
        }
    }

    // The legacy Aurora and libjingle sockets carry our actual source
    // address. A remote "relay" label alone cannot prove a privacy-safe
    // local allocation. Preserve the existing relay policy for admitted
    // peers, never use a peer-advertised address as an exception to privacy.
    fn send_direct(&self, peer: u64, ticket: &Ticket, sock: &UdpSocket, data: &[u8], addr: SocketAddr) -> bool {
        if !self.ticket_valid(peer, ticket) { return false; }
        let _ = sock.send_to(data, addr);
        true
    }

    fn port(&self) -> u16 {
        self.socket.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// Our addresses: LAN ones and, once STUN answered, the public one.
    fn candidates(&self) -> Vec<SocketAddr> {
        let port = self.port();
        let mut out = Vec::new();
        if let Some(p) = *self.public.lock().unwrap() {
            out.push(p);
        }
        for ip in local_ips() {
            out.push(SocketAddr::V4(SocketAddrV4::new(ip, port)));
        }
        out.push(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)));
        out.dedup();
        out
    }

    fn signal_peer(&self, peer: u64, answer: bool, ticket: &Ticket) {
        if !self.ticket_valid(peer, ticket) { return; }
        let Some(token) = self.peers.lock().unwrap().get(&peer).filter(|p| !p.failed).map(|p| p.receive_token) else { return };
        let mut b = SIGNAL_MAGIC.to_vec();
        b.push(answer as u8);
        b.extend_from_slice(&token.to_le_bytes());
        let c = self.candidates();
        b.push(c.len().min(16) as u8);
        for a in c.iter().take(16) {
            if let SocketAddr::V4(v4) = a {
                b.extend_from_slice(&v4.ip().octets());
                b.extend_from_slice(&v4.port().to_le_bytes());
            }
        }
        if self.ticket_valid(peer, ticket) { self.outside.signal(peer, b, ticket.clone()); }
    }

    /// A signalling message from `from` (through Steam): ours, or a
    /// libjingle candidate from an official client.
    pub fn on_signal(self: &Arc<Self>, from: u64, payload: &[u8]) {
        let Some((answer, token, candidates)) = parse_signal(payload) else {
            if let Some(c) = crate::jingle::Candidate::decode(payload) {
                self.on_official_candidate(from, c);
            }
            return;
        };
        let ticket = if answer { self.ticket(from) } else { self.admit_peer(from) };
        let Some(ticket) = ticket else { return };
        if !self.ticket_valid(from, &ticket) { return; }
        crate::log!("p2p: signal from {from}: {} address(es)", candidates.len());
        // A late answer is not a new inbound connection after Close/timeout.
        if answer && !self.peers.lock().unwrap().get(&from).is_some_and(|p| !p.failed) { return; }
        // They run Aurora: no libjingle session with them.
        let had_official = {
            let mut j = self.jingle.lock().unwrap();
            if !self.ticket_valid(from, &ticket) { return; }
            let had = j.knows(from);
            if had { j.forget(from); }
            had
        };
        if had_official {
            let mut socks = self.jsock.lock().unwrap();
            if !self.ticket_valid(from, &ticket) { return; }
            socks.remove(&from);
        }
        {
            let mut peers = self.peers.lock().unwrap();
            if !self.ticket_valid(from, &ticket) { return; }
            let p = if answer {
                let Some(p) = peers.get_mut(&from) else { return };
                p
            } else {
                peers.entry(from).or_insert_with(Peer::new)
            };
            if answer && p.addr.is_some() && p.token != token { return; }
            if p.failed {
                if answer { return; } // an answer to an expired attempt
                p.reopen();
            } else if p.token != 0 && p.token != token {
                // A connecting peer's answer already knows our current token.
                // A new inbound request, in contrast, starts a fresh pair.
                let advertised = p.receive_token;
                p.reopen();
                if answer { p.receive_token = advertised; }
            }
            p.token = token;
            p.answered = true;
            p.candidates = candidates;
            p.last_ping = Instant::now() - Duration::from_secs(1);
        }
        if !answer {
            self.signal_peer(from, true, &ticket);
        }
    }

    /// Start connecting to `to` (sends our addresses through Steam).
    fn ensure_peer(self: &Arc<Self>, to: u64, ticket: &Ticket) {
        let new = {
            let mut peers = self.peers.lock().unwrap();
            if !self.ticket_valid(to, ticket) { return; }
            let fresh = !peers.contains_key(&to);
            let p = peers.entry(to).or_insert_with(Peer::new);
            if p.failed {
                p.reopen();
                true
            } else {
                fresh
            }
        };
        if new {
            crate::log!("p2p: connecting to {to}");
            self.signal_peer(to, false, ticket);
            let known_sir = self.peers.lock().unwrap().get(&to).is_some_and(|p| p.answered);
            if !known_sir {
                self.start_official(to, ticket);
            }
        }
    }

    // ------------------------------------------------- official clients

    /// The UDP socket for an official peer (made on first use) and its local addresses.
    fn official_socket(self: &Arc<Self>, id: u64, ticket: &Ticket) -> Option<Vec<SocketAddr>> {
        let mut socks = self.jsock.lock().unwrap();
        if !self.ticket_valid(id, ticket) { return None; }
        let sock = match socks.get(&id) {
            Some(s) => s.clone(),
            None => {
                let s = Arc::new(UdpSocket::bind("0.0.0.0:0").ok()?);
                s.set_read_timeout(Some(Duration::from_millis(50))).ok()?;
                socks.insert(id, s.clone());
                let me = self.clone();
                let thread_sock = s.clone();
                let ticket = ticket.clone();
                std::thread::spawn(move || me.official_loop(id, thread_sock, ticket));
                s
            }
        };
        let port = sock.local_addr().ok()?.port();
        let mut ips = local_ips();
        if ips.is_empty() {
            ips.push(Ipv4Addr::LOCALHOST);
        }
        Some(ips.into_iter().map(|ip| SocketAddr::V4(SocketAddrV4::new(ip, port))).collect())
    }

    /// Reads one official peer's socket until the session is dropped.
    fn official_loop(self: Arc<Self>, id: u64, sock: Arc<UdpSocket>, ticket: Ticket) {
        let mut buf = vec![0u8; 65536];
        let mut stun_at: Option<Instant> = None;
        let mut public = false;
        loop {
            let current = self.jsock.lock().unwrap().get(&id).is_some_and(|s| Arc::ptr_eq(s, &sock));
            if !current || !self.ticket_valid(id, &ticket) {
                return;
            }
            if self.stun && !public && stun_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
                stun_at = Some(Instant::now());
                let server = *self.stun_server.lock().unwrap();
                let server = server.or_else(|| {
                    let s = resolve_stun();
                    *self.stun_server.lock().unwrap() = s;
                    s
                });
                if let Some(s) = server {
                    self.send_direct(id, &ticket, &sock, &stun_request(), s);
                }
            }
            let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
            let d = &buf[..n];
            let current = self.jsock.lock().unwrap().get(&id).is_some_and(|s| Arc::ptr_eq(s, &sock));
            if !current || !self.ticket_valid(id, &ticket) || !self.relay.lock().unwrap().permits(id, from) { continue; }
            if let Some(addr) = parse_stun_response(d) {
                public = true;
                let mut j = self.jingle.lock().unwrap();
                if !self.ticket_valid(id, &ticket) { return; }
                j.set_public(id, addr);
            } else {
                let mut j = self.jingle.lock().unwrap();
                if !self.ticket_valid(id, &ticket) { return; }
                j.on_datagram(id, from, d);
            }
            self.flush_official();
        }
    }

    fn start_official(self: &Arc<Self>, to: u64, ticket: &Ticket) {
        let Some(local) = self.official_socket(to, ticket) else { return };
        {
            let mut j = self.jingle.lock().unwrap();
            if !self.ticket_valid(to, ticket) { return; }
            j.ensure(to, local);
            j.start(to);
        }
        self.flush_official();
    }

    fn on_official_candidate(self: &Arc<Self>, from: u64, c: crate::jingle::Candidate) {
        let Some(ticket) = self.admit_peer(from) else { return };
        if self.peers.lock().unwrap().get(&from).is_some_and(|p| p.answered) {
            return; // a Aurora player: our own protocol
        }
        let is_relay = c.kind.eq_ignore_ascii_case("relay");
        if is_relay {
            let Ok(ip) = c.address.parse() else { return };
            let mut policy = self.relay.lock().unwrap();
            if !policy.enabled || !self.ticket_valid(from, &ticket) { return; }
            let set = policy.advertised.entry(from).or_default();
            let addr = SocketAddr::new(ip, c.port);
            if set.len() >= 64 && !set.contains(&addr) { return; }
            set.insert(addr);
        }
        let Some(local) = self.official_socket(from, &ticket) else { return };
        {
            let policy = self.relay.lock().unwrap();
            if is_relay && !policy.enabled { return; }
            let mut j = self.jingle.lock().unwrap();
            if !self.ticket_valid(from, &ticket) { return; }
            j.ensure(from, local);
            j.on_candidate(from, c);
        }
        self.flush_official();
    }

    /// Carry out what the libjingle side asked for.
    fn flush_official(&self) {
        loop {
            let (out, tickets) = {
                let mut j = self.jingle.lock().unwrap();
                let tickets = self.privacy.lock().unwrap().snapshot();
                (j.take_out(), tickets)
            };
            let valid = |peer: u64| tickets.get(&peer)
                .filter(|ticket| self.ticket_valid(peer, ticket));
            if out.datagrams.is_empty() && out.signals.is_empty() && out.delivered.is_empty() && out.opened.is_empty() && out.closed.is_empty() && out.requests.is_empty() {
                return;
            }
            {
                let relay = self.relay.lock().unwrap();
                let socks = self.jsock.lock().unwrap();
                for (peer, to, d) in &out.datagrams {
                    if !relay.permits(*peer, *to) { continue; }
                    if let (Some(s), Some(ticket)) = (socks.get(peer), valid(*peer)) {
                        self.send_direct(*peer, ticket, s, d, *to);
                    }
                }
            }
            for (to, c) in out.signals {
                if let Some(ticket) = valid(to) { self.outside.signal_official(to, c, ticket.clone()); }
            }
            for id in out.requests {
                if valid(id).is_some() { self.outside.session_request(id); }
            }
            if !out.delivered.is_empty() {
                let mut by_peer: HashMap<u64, Vec<(i32, Vec<u8>)>> = HashMap::new();
                for (id, ch, data) in out.delivered {
                    by_peer.entry(id).or_default().push((ch, data));
                }
                for (id, msgs) in by_peer {
                    if let Some(ticket) = valid(id) { self.deliver(id, ticket, msgs); }
                }
            }
            for id in out.opened {
                let Some(ticket) = valid(id) else { continue };
                // Send what the game queued while connecting.
                let waiting: Vec<(i32, bool, Vec<u8>)> = {
                    let mut peers = self.peers.lock().unwrap();
                    if !self.ticket_valid(id, ticket) { continue; }
                    let p = peers.entry(id).or_insert_with(Peer::new);
                    p.official = true;
                    p.failed = false;
                    p.waiting.drain(..).collect()
                };
                crate::log!("p2p: {id} is on the official client; {} queued packet(s) go now", waiting.len());
                let mut j = self.jingle.lock().unwrap();
                if !self.ticket_valid(id, ticket) { continue; }
                for (ch, rel, data) in waiting {
                    j.send(id, ch, rel, &data);
                }
            }
            for id in out.closed {
                let Some(ticket) = valid(id) else { continue };
                {
                    let mut socks = self.jsock.lock().unwrap();
                    if !self.ticket_valid(id, ticket) { continue; }
                    socks.remove(&id);
                }
                let had = {
                    let mut peers = self.peers.lock().unwrap();
                    if !self.ticket_valid(id, ticket) { continue; }
                    match peers.get_mut(&id) {
                        Some(p) if p.addr.is_none() => {
                            p.expire();
                            true
                        }
                        Some(_) => false,
                        None => true,
                    }
                };
                if had && self.ticket_valid(id, ticket) {
                    self.outside.connect_failed(id);
                }
            }
        }
    }

    pub fn send(self: &Arc<Self>, to: u64, data: &[u8], send_type: i32, channel: i32) -> bool {
        let rel = reliable(send_type);
        if data.is_empty() || data.len() > if rel { MAX_RELIABLE } else { MAX_UNRELIABLE } || to == 0 {
            return false;
        }
        let Some(ticket) = self.admit_peer(to) else { return false };
        self.ensure_peer(to, &ticket);
        let sir_connected = self.peers.lock().unwrap().get(&to).is_some_and(|p| p.addr.is_some());
        if !sir_connected {
            let sent = {
                let mut j = self.jingle.lock().unwrap();
                if !self.ticket_valid(to, &ticket) { return false; }
                j.send(to, channel, rel, data)
            };
            if sent {
                self.flush_official();
                return self.ticket_valid(to, &ticket);
            }
        }
        let mut peers = self.peers.lock().unwrap();
        let Some(p) = peers.get_mut(&to) else { return false };
        if !self.ticket_valid(to, &ticket) || p.failed { return false; }
        match p.addr {
            Some(addr) => {
                let token = p.token;
                return self.transmit(p, to, &ticket, token, addr, channel, rel, data);
            }
            None => {
                if p.waiting.len() < 1024 {
                    p.waiting.push_back((channel, rel, data.to_vec()));
                }
            }
        }
        true
    }

    fn header(&self, kind: u8, to: u64, token: u64) -> Vec<u8> {
        let mut b = Vec::with_capacity(HEADER + CHUNK + 16);
        b.extend_from_slice(MAGIC);
        b.push(kind);
        b.extend_from_slice(&self.me.to_le_bytes());
        b.extend_from_slice(&to.to_le_bytes());
        // Proves to the receiver that we got its token through Steam.
        b.extend_from_slice(&token.to_le_bytes());
        b
    }

    #[allow(clippy::too_many_arguments)]
    fn transmit(&self, p: &mut Peer, to: u64, ticket: &Ticket, token: u64, addr: SocketAddr, channel: i32, rel: bool, data: &[u8]) -> bool {
        if !rel {
            let mut b = self.header(UNRELIABLE, to, token);
            b.extend_from_slice(&channel.to_le_bytes());
            b.extend_from_slice(data);
            return self.send_direct(to, ticket, &self.socket, &b, addr);
        }
        let ch = p.channels.entry(channel).or_default();
        let parts: Vec<&[u8]> = data.chunks(CHUNK).collect();
        let count = parts.len() as u16;
        for (i, part) in parts.into_iter().enumerate() {
            let seq = ch.next_seq;
            ch.next_seq = ch.next_seq.wrapping_add(1);
            let mut b = self.header(RELIABLE, to, token);
            b.extend_from_slice(&channel.to_le_bytes());
            b.extend_from_slice(&seq.to_le_bytes());
            b.extend_from_slice(&(i as u16).to_le_bytes());
            b.extend_from_slice(&count.to_le_bytes());
            b.extend_from_slice(part);
            if !self.send_direct(to, ticket, &self.socket, &b, addr) { return false; }
            ch.unacked.insert(seq, (b, Instant::now(), 1));
        }
        true
    }

    pub fn available(&self, channel: i32) -> Option<usize> {
        let mut inbox = self.inbox.lock().unwrap();
        let q = inbox.get_mut(&channel)?;
        while let Some((peer, ticket, data)) = q.front() {
            if self.ticket_valid(*peer, ticket) { return Some(data.len()); }
            q.pop_front();
        }
        inbox.remove(&channel);
        None
    }

    pub fn read(&self, channel: i32) -> Option<(u64, Vec<u8>)> {
        let mut inbox = self.inbox.lock().unwrap();
        let q = inbox.get_mut(&channel)?;
        let mut message = None;
        while let Some((peer, ticket, data)) = q.pop_front() {
            if self.ticket_valid(peer, &ticket) {
                message = Some((peer, data));
                break;
            }
        }
        if q.is_empty() { inbox.remove(&channel); }
        message
    }

    pub fn close(&self, peer: u64) -> bool {
        if self.ticket(peer).is_none() {
            self.retire_privacy(peer);
            return self.peers.lock().unwrap().remove(&peer).is_some();
        }
        let official = {
            let mut j = self.jingle.lock().unwrap();
            let k = j.knows(peer);
            j.close(peer);
            k
        };
        self.flush_official();
        self.jsock.lock().unwrap().remove(&peer);
        self.relay.lock().unwrap().advertised.remove(&peer);
        let existed = self.peers.lock().unwrap().remove(&peer).is_some() || official;
        self.retire_privacy(peer);
        existed
    }

    fn set_allow_relay(&self, allow: bool) {
        let mut relay = self.relay.lock().unwrap();
        if relay.enabled == allow { return; }
        relay.enabled = allow;
        if !allow {
            let mut j = self.jingle.lock().unwrap();
            for id in relay.advertised.keys().copied() {
                if j.link(id).is_some_and(|(a, _, via)| via || !relay.permits(id, a)) {
                    j.forget(id);
                    self.jsock.lock().unwrap().remove(&id);
                    if let Some(p) = self.peers.lock().unwrap().get_mut(&id) {
                        if p.addr.is_none() { p.expire(); }
                    }
                }
            }
        }
    }

    /// (connected, connecting, failed, address).
    pub fn state(&self, peer: u64) -> Option<(bool, bool, bool, Option<SocketAddr>, usize)> {
        let Some(ticket) = self.ticket(peer) else {
            self.retire_privacy(peer);
            let p = self.peers.lock().unwrap();
            return p.contains_key(&peer).then_some((false, false, true, None, 0));
        };
        {
            let j = self.jingle.lock().unwrap();
            if !self.ticket_valid(peer, &ticket) { return Some((false, false, true, None, 0)); }
            if j.is_open(peer) {
                return Some((true, false, false, j.link(peer).map(|l| l.0), j.queued(peer)));
            }
        }
        let peers = self.peers.lock().unwrap();
        let p = peers.get(&peer)?;
        if !self.ticket_valid(peer, &ticket) { return Some((false, false, true, None, 0)); }
        let queued = p.waiting.len() + p.channels.values().map(|c| c.unacked.len()).sum::<usize>();
        Some((p.addr.is_some(), p.addr.is_none() && !p.failed, p.failed, p.addr, queued))
    }

    fn run(self: Arc<Self>, stun: bool) {
        let mut stun_at = Instant::now() - Duration::from_secs(60);
        let mut stun_server: Option<SocketAddr> = None;
        let mut buf = vec![0u8; 65536];
        loop {
            let admitted = self.privacy.lock().unwrap().peers();
            if stun && admitted.into_iter().any(|peer| self.ticket(peer).is_some())
                && self.public.lock().unwrap().is_none() && stun_at.elapsed() > Duration::from_secs(5) {
                stun_at = Instant::now();
                if stun_server.is_none() {
                    stun_server = resolve_stun();
                }
                if let Some(s) = stun_server {
                    let admitted = self.privacy.lock().unwrap().peers();
                    if admitted.into_iter().any(|peer| self.ticket(peer).is_some()) {
                        let _ = self.socket.send_to(&stun_request(), s);
                    }
                }
            }
            match self.socket.recv_from(&mut buf) {
                Ok((n, from)) => self.on_datagram(&buf[..n], from),
                Err(_) => {}
            }
            self.tick();
        }
    }

    fn on_datagram(&self, d: &[u8], from: SocketAddr) {
        if let Some(addr) = parse_stun_response(d) {
            let first = self.public.lock().unwrap().replace(addr).is_none();
            if first {
                crate::log!("p2p: public address {addr}");
                // Tell peers we're still trying to reach about it.
                let pending: Vec<u64> = self.peers.lock().unwrap().iter().filter(|(_, p)| p.addr.is_none()).map(|(id, _)| *id).collect();
                for id in pending {
                    if let Some(ticket) = self.ticket(id) {
                        self.signal_peer(id, false, &ticket);
                    }
                }
            }
            return;
        }
        if d.len() < HEADER || &d[..4] != MAGIC {
            return;
        }
        let kind = d[4];
        let src = u64::from_le_bytes(d[5..13].try_into().unwrap());
        let dst = u64::from_le_bytes(d[13..21].try_into().unwrap());
        let token = u64::from_le_bytes(d[21..29].try_into().unwrap());
        if dst != self.me {
            return;
        }
        let Some(ticket) = self.ticket(src) else { return };
        let body = &d[HEADER..];
        let mut deliver: Vec<(i32, Vec<u8>)> = Vec::new();
        // (Routing to other modules happens in deliver().)
        let mut request = false;
        {
            let mut peers = self.peers.lock().unwrap();
            let Some(p) = peers.get_mut(&src) else { return };
            if !self.ticket_valid(src, &ticket) || !p.accepts(token) {
                return;
            }
            p.last_heard = Some(Instant::now());
            let their_token = p.token;
            if p.addr != Some(from) && matches!(kind, PING | PONG) || p.addr.is_none() {
                if p.addr.is_none() {
                    crate::log!("p2p: connected to {src} at {from}");
                }
                p.addr = Some(from);
                p.failed = false;
                // Flush what waited for the connection.
                let waiting: Vec<_> = p.waiting.drain(..).collect();
                for (ch, rel, data) in waiting {
                    if !self.transmit(p, src, &ticket, their_token, from, ch, rel, &data) { return; }
                }
            }
            match kind {
                PING => {
                    let b = self.header(PONG, src, their_token);
                    if !self.send_direct(src, &ticket, &self.socket, &b, from) { return; }
                }
                PONG => p.rtt = Some(p.last_ping.elapsed()),
                UNRELIABLE if body.len() >= 4 => {
                    deliver.push((i32::from_le_bytes(body[..4].try_into().unwrap()), body[4..].to_vec()));
                }
                RELIABLE if body.len() >= 12 => {
                    let ch = i32::from_le_bytes(body[..4].try_into().unwrap());
                    let seq = u32::from_le_bytes(body[4..8].try_into().unwrap());
                    let idx = u16::from_le_bytes(body[8..10].try_into().unwrap());
                    let count = u16::from_le_bytes(body[10..12].try_into().unwrap());
                    let part = &body[12..];
                    if count == 0 || idx >= count || part.len() > MAX_RELIABLE {
                        return;
                    }
                    if !p.channels.contains_key(&ch) && p.channels.len() >= MAX_CHANNELS {
                        return;
                    }
                    let c = p.channels.entry(ch).or_default();
                    let in_window = seq.wrapping_sub(c.expect) < 1 << 30;
                    if seq != c.expect && (!in_window || c.early.len() >= MAX_EARLY) {
                        if !in_window {
                            let mut ack = self.header(ACK, src, their_token);
                            ack.extend_from_slice(&ch.to_le_bytes());
                            ack.extend_from_slice(&seq.to_le_bytes());
                            self.send_direct(src, &ticket, &self.socket, &ack, from);
                        }
                        return;
                    }
                    let mut ack = self.header(ACK, src, their_token);
                    ack.extend_from_slice(&ch.to_le_bytes());
                    ack.extend_from_slice(&seq.to_le_bytes());
                    if !self.send_direct(src, &ticket, &self.socket, &ack, from) { return; }
                    c.early.entry(seq).or_insert_with(|| (idx, count, part.to_vec()));
                    while let Some((idx, count, part)) = c.early.remove(&c.expect) {
                        c.expect = c.expect.wrapping_add(1);
                        if idx == 0 {
                            c.assembling.clear();
                            c.oversized = false;
                        }
                        if c.oversized {
                            continue;
                        }
                        if c.assembling.len().saturating_add(part.len()) > MAX_RELIABLE {
                            c.assembling.clear();
                            c.oversized = true;
                            continue;
                        }
                        c.assembling.extend_from_slice(&part);
                        if (idx as u32) + 1 >= count as u32 {
                            deliver.push((ch, std::mem::take(&mut c.assembling)));
                        }
                    }
                }
                ACK if body.len() >= 8 => {
                    let ch = i32::from_le_bytes(body[..4].try_into().unwrap());
                    let seq = u32::from_le_bytes(body[4..8].try_into().unwrap());
                    if let Some(c) = p.channels.get_mut(&ch) {
                        c.unacked.remove(&seq);
                    }
                }
                _ => {}
            }
        }
        if !deliver.is_empty() {
            let mut peers = self.peers.lock().unwrap();
            if let Some(p) = peers.get_mut(&src).filter(|p| !p.announced) {
                p.announced = true;
                request = true;
            }
        }
        if request && self.ticket_valid(src, &ticket) {
            self.outside.session_request(src);
        }
        self.deliver(src, &ticket, deliver);
    }

    /// Packets for ReadP2PPacket (or the module owning their channel).
    fn deliver(&self, src: u64, ticket: &Ticket, mut msgs: Vec<(i32, Vec<u8>)>) {
        if !self.ticket_valid(src, ticket) { return; }
        msgs.retain(|(ch, data)| self.ticket_valid(src, ticket) && !self.outside.route(src, *ch, data));
        if msgs.is_empty() {
            return;
        }
        let mut inbox = self.inbox.lock().unwrap();
        for (ch, data) in msgs {
            if !self.ticket_valid(src, ticket) { break; }
            if inbox.len() >= MAX_CHANNELS && !inbox.contains_key(&ch) { continue; }
            let q = inbox.entry(ch).or_default();
            if q.len() < 8192 {
                q.push(src, data.capacity(), (src, ticket.clone(), data));
                if q.is_empty() { inbox.remove(&ch); }
            }
        }
    }

    /// Pings, retransmissions and timeouts (called ~20 times a second).
    fn tick(&self) {
        self.retire_disallowed();
        self.jingle.lock().unwrap().tick();
        self.flush_official();
        let now = Instant::now();
        let mut failed = Vec::new();
        // Players whose official client answered: their own timeouts apply.
        let official: std::collections::HashSet<u64> = {
            let j = self.jingle.lock().unwrap();
            self.peers.lock().unwrap().keys().copied().filter(|id| j.heard(*id) || j.is_open(*id)).collect()
        };
        let mut peers = self.peers.lock().unwrap();
        for (id, p) in peers.iter_mut() {
            let Some(ticket) = self.ticket(*id) else { continue };
            if p.official || official.contains(id) {
                continue;
            }
            if p.token != 0 && (p.addr.is_none() || p.last_ping.elapsed() > Duration::from_secs(2)) && p.last_ping.elapsed() > Duration::from_millis(200) {
                p.last_ping = now;
                let b = self.header(PING, *id, p.token);
                let targets: Vec<SocketAddr> = match p.addr {
                    Some(a) => vec![a],
                    None => p.candidates.clone(),
                };
                for a in targets {
                    if !self.send_direct(*id, &ticket, &self.socket, &b, a) { break; }
                }
            }
            if p.timed_out(now) {
                p.expire();
                failed.push(*id);
            }
            let Some(addr) = p.addr else { continue };
            for c in p.channels.values_mut() {
                for (_, (b, sent, tries)) in c.unacked.iter_mut() {
                    if sent.elapsed() > Duration::from_millis(150 * (*tries as u64).min(8)) {
                        if !self.send_direct(*id, &ticket, &self.socket, b, addr) { break; }
                        *sent = now;
                        *tries += 1;
                    }
                }
            }
        }
        drop(peers);
        for id in failed {
            crate::log!("p2p: couldn't reach {id}");
            self.outside.connect_failed(id);
        }
    }
}

fn parse_signal(d: &[u8]) -> Option<(bool, u64, Vec<SocketAddr>)> {
    if d.len() < 14 || &d[..4] != SIGNAL_MAGIC {
        return None;
    }
    let answer = d[4] == 1;
    let token = u64::from_le_bytes(d[5..13].try_into().ok()?);
    let n = d[13] as usize;
    let mut out = Vec::new();
    for i in 0..n {
        let at = 14 + i * 6;
        let c = d.get(at..at + 6)?;
        out.push(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(c[0], c[1], c[2], c[3]), u16::from_le_bytes([c[4], c[5]]))));
    }
    (token != 0).then_some((answer, token, out))
}

/// This PC's IPv4 addresses (the one used for the internet first).
fn local_ips() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
        if s.connect("8.8.8.8:53").is_ok() {
            if let Ok(SocketAddr::V4(a)) = s.local_addr() {
                out.push(*a.ip());
            }
        }
    }
    out
}

fn resolve_stun() -> Option<SocketAddr> {
    use std::net::ToSocketAddrs;
    ["stun.l.google.com:19302", "stun.cloudflare.com:3478"].iter().find_map(|h| h.to_socket_addrs().ok()?.find(|a| a.is_ipv4()))
}

/// STUN binding request (RFC 5389).
fn stun_request() -> Vec<u8> {
    let mut b = vec![0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42];
    b.extend_from_slice(&random_u64().to_le_bytes());
    b.extend_from_slice(&(random_u64() as u32).to_le_bytes());
    b
}

fn parse_stun_response(d: &[u8]) -> Option<SocketAddr> {
    if d.len() < 20 || d[0] != 0x01 || d[1] != 0x01 || d[4..8] != [0x21, 0x12, 0xA4, 0x42] {
        return None;
    }
    let mut at = 20;
    while at + 4 <= d.len() {
        let kind = u16::from_be_bytes([d[at], d[at + 1]]);
        let len = u16::from_be_bytes([d[at + 2], d[at + 3]]) as usize;
        let v = d.get(at + 4..at + 4 + len)?;
        // XOR-MAPPED-ADDRESS (or MAPPED-ADDRESS), IPv4.
        if (kind == 0x0020 || kind == 0x0001) && len >= 8 && v[1] == 0x01 {
            let mut port = u16::from_be_bytes([v[2], v[3]]);
            let mut ip = [v[4], v[5], v[6], v[7]];
            if kind == 0x0020 {
                port ^= 0x2112;
                for (i, b) in ip.iter_mut().enumerate() {
                    *b ^= [0x21, 0x12, 0xA4, 0x42][i];
                }
            }
            return Some(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(ip), port)));
        }
        at += 4 + len.div_ceil(4) * 4;
    }
    None
}

// ------------------------------------------------- the game's endpoint

/// Signalling through Steam and callbacks into the game.
struct Steam { me: u64 }

impl Outside for Steam {
    fn direct_peer_scope(&self, me: u64, peer: u64) -> Option<Scope> {
        if me != self.me { return None; }
        crate::state::direct_peer_scope(me, peer)
    }

    fn signal(&self, to: u64, payload: Vec<u8>, ticket: Ticket) {
        let me = self.me;
        std::thread::spawn(move || {
            if !ticket.valid_for(to, crate::state::direct_peer_scope(me, to)) { return; }
            // Steam's P2P signalling message, and a lobby message addressed
            // to that player when we share a lobby.
            let lobby = crate::lobby::members_of_joined().into_iter().find(|(_, m)| m.contains(&to)).map(|(id, _)| id).unwrap_or(0);
            if ticket.valid_for(to, crate::state::direct_peer_scope(me, to)) {
                let _ = crate::ipc::request(Request::Signal { to, data: payload, lobby });
            }
        });
    }
    fn signal_official(&self, to: u64, payload: Vec<u8>, ticket: Ticket) {
        let me = self.me;
        std::thread::spawn(move || {
            if ticket.valid_for(to, crate::state::direct_peer_scope(me, to)) {
                let _ = crate::ipc::request(Request::Signal { to, data: payload, lobby: 0 });
            }
        });
    }
    fn session_request(&self, from: u64) {
        let mut b = Bytes::new(8);
        b.u64(0, from);
        lock().post(P2P_SESSION_REQUEST, b.0);
    }
    fn connect_failed(&self, to: u64) {
        // P2PSessionConnectFail_t: remote, EP2PSessionError (4 = timeout).
        let mut b = Bytes::new(16);
        b.u64(0, to).u8(8, 4);
        lock().post(P2P_SESSION_CONNECT_FAIL, b.0);
    }
}

static EP: OnceLock<Option<Arc<Endpoint>>> = OnceLock::new();
static RELAY_PREFERENCE: Mutex<bool> = Mutex::new(true);

fn make_endpoint(allow_relay: bool) -> Option<Arc<Endpoint>> {
    let me = lock().me();
    match Endpoint::start(me, Box::new(Steam { me }), true) {
        Ok(e) => {
            e.set_allow_relay(allow_relay);
            crate::log!("p2p: listening on UDP {}", e.port());
            Some(e)
        }
        Err(err) => {
            crate::log!("p2p: no UDP socket: {err}");
            None
        }
    }
}

fn ep() -> Option<&'static Arc<Endpoint>> {
    if lock().session.is_none() { return None; }
    if let Some(ready) = EP.get() { return ready.as_ref(); }
    let policy = RELAY_PREFERENCE.lock().unwrap();
    EP.get_or_init(|| make_endpoint(*policy)).as_ref()
}

// A refused initial peer must not even start discovery. Existing endpoints
// still retire their local receipts when the current policy rejects a peer.
fn allowed_before_endpoint(peer: u64) -> bool {
    let me = lock().me();
    let allowed = crate::state::permits_direct_peer(me, peer);
    if !allowed {
        if let Some(Some(e)) = EP.get() { e.retire_privacy(peer); }
    }
    allowed
}

/// A signalling message arrived from another player.
pub fn signal(from: u64, payload: &[u8]) {
    if !allowed_before_endpoint(from) { return; }
    if let Some(e) = ep() {
        e.on_signal(from, payload);
    }
}

pub fn lobby_changed(_lobby: u64) {}
pub fn left_lobby(_lobby: u64) {}

extern "C" fn send_p2p(_t: This, to: u64, data: *const u8, len: u32, send_type: i32, channel: i32) -> bool {
    if !allowed_before_endpoint(to) { return false; }
    ep().is_some_and(|e| e.send(to, slice(data, len as usize), send_type, channel))
}

extern "C" fn available(_t: This, size: *mut u32, channel: i32) -> bool {
    match ep().and_then(|e| e.available(channel)) {
        Some(n) => {
            put(size, n as u32);
            true
        }
        None => {
            put(size, 0);
            false
        }
    }
}

extern "C" fn read_p2p(_t: This, dest: *mut u8, cap: u32, size: *mut u32, remote: *mut u64, channel: i32) -> bool {
    let Some((from, data)) = ep().and_then(|e| e.read(channel)) else { return false };
    let n = data.len().min(cap as usize);
    if !dest.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dest, n) };
    }
    put(size, n as u32);
    put(remote, from);
    true
}

extern "C" fn accept(_t: This, user: u64) -> bool {
    if !allowed_before_endpoint(user) { return false; }
    ep().is_some_and(|e| e.current_scope(user).is_some())
}

extern "C" fn close(_t: This, user: u64) -> bool {
    ep().is_some_and(|e| e.close(user))
}

extern "C" fn close_channel(_t: This, _user: u64, _channel: i32) -> bool {
    true
}

/// P2PSessionState_t: active, connecting, error, relay, bytes and packets
/// queued, remote IP and port.
extern "C" fn session_state(_t: This, user: u64, out: *mut u8) -> bool {
    let Some(e) = ep() else { return false };
    let Some((mut active, mut connecting, mut failed, mut addr, mut queued)) = e.state(user) else { return false };
    let mut via_relay = active && e.jingle.lock().unwrap().link(user).is_some_and(|(_, _, via)| via);
    if e.ticket(user).is_none() {
        active = false;
        connecting = false;
        failed = true;
        addr = None;
        via_relay = false;
        queued = 0;
    }
    if !out.is_null() {
        let mut b = Bytes::new(20);
        b.u8(0, active as u8).u8(1, connecting as u8).u8(2, if failed { 4 } else { 0 }).u8(3, via_relay as u8).i32(8, queued as i32);
        if let Some(SocketAddr::V4(a)) = addr {
            b.u32(12, u32::from(*a.ip())).u32(16, a.port() as u32);
        }
        unsafe { std::ptr::copy_nonoverlapping(b.0.as_ptr(), out, 20) };
    }
    true
}

extern "C" fn allow_relay(_t: This, allow: bool) -> bool {
    if lock().session.is_none() { return false; }
    // Setting a preference must not bind a socket or start discovery.
    let mut policy = RELAY_PREFERENCE.lock().unwrap();
    *policy = allow;
    if let Some(Some(e)) = EP.get() { e.set_allow_relay(allow); }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;

    #[test]
    fn g14_p2p_reopen_after_link_timeout_resets_token_and_reliable_window() {
        let mut p = Peer::new();
        let old = p.receive_token;
        let now = Instant::now();
        p.token = 9;
        p.answered = true;
        p.addr = Some(SocketAddr::from(([127, 0, 0, 1], 1234)));
        p.last_heard = Some(now);
        p.waiting.push_back((3, true, vec![17]));
        let ch = p.channels.entry(3).or_default();
        ch.unacked.insert(4, (vec![4], now, 1));
        ch.early.insert(7, (0, 1, vec![7]));
        ch.assembling.push(99);
        ch.next_seq = 5;
        assert!(!p.timed_out(now + LINK_TIMEOUT));
        assert!(p.timed_out(now + LINK_TIMEOUT + Duration::from_millis(1)));
        p.expire();
        assert!(!p.accepts(old));
        assert!(p.waiting.is_empty() && p.channels.is_empty());
        p.reopen();
        assert_ne!(old, p.receive_token);
        p.token = 10;
        assert!(!p.accepts(old) && p.accepts(p.receive_token));
        let ch = p.channels.entry(3).or_default();
        assert_eq!((ch.next_seq, ch.expect), (0, 0));
        assert!(ch.unacked.is_empty() && ch.early.is_empty() && ch.assembling.is_empty());
        p.answered = true;
        assert!(p.timed_out(p.since + CONNECT_TIMEOUT + Duration::from_millis(1)));
    }

    #[test]
    fn disabling_relay_keeps_direct_addresses_available() {
        let direct = SocketAddr::from(([127, 0, 0, 1], 1001));
        let relay = SocketAddr::from(([127, 0, 0, 1], 1002));
        let mut policy = RelayPolicy { enabled: true, advertised: HashMap::new() };
        policy.advertised.entry(8).or_default().insert(relay);
        assert!(policy.permits(8, relay));
        policy.enabled = false;
        assert!(!policy.permits(8, relay));
        assert!(policy.permits(8, direct));
    }

    /// Signalling between two endpoints in one process (stands in for Steam).
    struct Wire {
        other: Mutex<Weak<Endpoint>>,
        me: u64,
        requests: Mutex<Vec<u64>>,
    }

    impl Outside for Arc<Wire> {
        fn direct_peer_scope(&self, me: u64, peer: u64) -> Option<Scope> { privacy::synthetic_scope(me, peer) }
        fn signal(&self, _to: u64, payload: Vec<u8>, _ticket: Ticket) {
            let other = self.other.lock().unwrap().upgrade();
            let me = self.me;
            std::thread::spawn(move || {
                if let Some(o) = other {
                    o.on_signal(me, &payload);
                }
            });
        }
        fn session_request(&self, from: u64) {
            self.requests.lock().unwrap().push(from);
        }
        fn connect_failed(&self, _to: u64) {}
    }

    fn wait_for(ep: &Endpoint, ch: i32) -> Option<(u64, Vec<u8>)> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if let Some(m) = ep.read(ch) {
                return Some(m);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn two_players_exchange_packets() {
        let (a_id, b_id) = (76561198000000001u64, 76561198000000002u64);
        let wa = Arc::new(Wire { other: Mutex::new(Weak::new()), me: a_id, requests: Mutex::default() });
        let wb = Arc::new(Wire { other: Mutex::new(Weak::new()), me: b_id, requests: Mutex::default() });
        let a = Endpoint::start(a_id, Box::new(wa.clone()), false).unwrap();
        let b = Endpoint::start(b_id, Box::new(wb.clone()), false).unwrap();
        *wa.other.lock().unwrap() = Arc::downgrade(&b);
        *wb.other.lock().unwrap() = Arc::downgrade(&a);

        // Sent before any connection exists: waits, then arrives.
        assert!(a.send(b_id, b"hello", 2, 0));
        assert_eq!(wait_for(&b, 0), Some((a_id, b"hello".to_vec())));
        assert_eq!(wb.requests.lock().unwrap().as_slice(), &[a_id], "P2PSessionRequest once");

        // A reliable message bigger than one datagram, on another channel.
        let big: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
        assert!(b.send(a_id, &big, 2, 3));
        assert_eq!(wait_for(&a, 3), Some((b_id, big)));

        // Unreliable, and order kept for reliable ones.
        assert!(a.send(b_id, b"u", 0, 1));
        assert_eq!(wait_for(&b, 1).map(|m| m.1), Some(b"u".to_vec()));
        for i in 0..50u8 {
            assert!(a.send(b_id, &[i], 3, 2));
        }
        for i in 0..50u8 {
            assert_eq!(wait_for(&b, 2).map(|m| m.1), Some(vec![i]));
        }
        assert!(matches!(a.state(b_id), Some((true, false, false, Some(_), _))));
        // Unreliable packets over Steam's limit are refused, like Steam does.
        assert!(!a.send(b_id, &[0u8; 1300], 0, 0));
    }

    #[test]
    fn stun_and_signal_parsing() {
        // XOR-MAPPED-ADDRESS for 203.0.113.5:40000.
        let ip = [203u8, 0, 113, 5];
        let mut d = vec![0x01, 0x01, 0x00, 0x0c, 0x21, 0x12, 0xA4, 0x42];
        d.extend_from_slice(&[0; 12]);
        d.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
        d.extend_from_slice(&(40000u16 ^ 0x2112).to_be_bytes());
        for (i, b) in ip.iter().enumerate() {
            d.push(b ^ [0x21, 0x12, 0xA4, 0x42][i]);
        }
        assert_eq!(parse_stun_response(&d), Some("203.0.113.5:40000".parse().unwrap()));
        let mut s = SIGNAL_MAGIC.to_vec();
        s.push(0);
        s.extend_from_slice(&7u64.to_le_bytes());
        s.push(1);
        s.extend_from_slice(&[192, 168, 1, 2]);
        s.extend_from_slice(&5000u16.to_le_bytes());
        assert_eq!(parse_signal(&s), Some((false, 7, vec!["192.168.1.2:5000".parse().unwrap()])));
    }

    /// Signalling to a stand-in official client: candidates only.
    struct ToOfficial {
        tx: Mutex<std::sync::mpsc::Sender<Vec<u8>>>,
        requests: Mutex<Vec<u64>>,
    }

    impl Outside for Arc<ToOfficial> {
        fn direct_peer_scope(&self, me: u64, peer: u64) -> Option<Scope> { privacy::synthetic_scope(me, peer) }
        fn signal(&self, _to: u64, payload: Vec<u8>, _ticket: Ticket) {
            // Our own signal: an official client can't read it.
            assert!(crate::jingle::Candidate::decode(&payload).is_none());
        }
        fn signal_official(&self, _to: u64, payload: Vec<u8>, _ticket: Ticket) {
            let _ = self.tx.lock().unwrap().send(payload);
        }
        fn session_request(&self, from: u64) {
            self.requests.lock().unwrap().push(from);
        }
        fn connect_failed(&self, _to: u64) {}
    }

    /// A bare libjingle state machine on its own UDP socket, standing in
    /// for Valve's client.
    struct Official {
        id: u64,
        sock: UdpSocket,
        j: crate::jingle::Jingle,
        got: Vec<(u64, i32, Vec<u8>)>,
    }

    impl Official {
        fn new(id: u64) -> Self {
            let ip = local_ips().first().copied().unwrap_or(Ipv4Addr::LOCALHOST);
            let sock = UdpSocket::bind(SocketAddrV4::new(ip, 0)).unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
            Official { id, sock, j: crate::jingle::Jingle::new(), got: Vec::new() }
        }
        /// Run a bit: our signals in, its signals out to `ep`.
        fn step(&mut self, us: u64, ep: &Arc<Endpoint>, rx: &std::sync::mpsc::Receiver<Vec<u8>>) {
            let local = vec![self.sock.local_addr().unwrap()];
            while let Ok(c) = rx.try_recv() {
                self.j.ensure(us, local.clone());
                self.j.on_candidate(us, crate::jingle::Candidate::decode(&c).unwrap());
            }
            let mut buf = [0u8; 65536];
            while let Ok((n, from)) = self.sock.recv_from(&mut buf) {
                self.j.on_datagram(us, from, &buf[..n]);
            }
            self.j.tick();
            let out = self.j.take_out();
            for (_, to, d) in out.datagrams {
                let _ = self.sock.send_to(&d, to);
            }
            for (_, c) in out.signals {
                ep.on_signal(self.id, &c);
            }
            self.got.extend(out.delivered);
        }
    }

    fn official_pair() -> (u64, u64, Arc<Endpoint>, Arc<ToOfficial>, std::sync::mpsc::Receiver<Vec<u8>>, Official) {
        let (us, them) = (76561198000000011u64, 76561198000000012u64);
        let (tx, rx) = std::sync::mpsc::channel();
        let w = Arc::new(ToOfficial { tx: Mutex::new(tx), requests: Mutex::default() });
        let ep = Endpoint::start(us, Box::new(w.clone()), false).unwrap();
        (us, them, ep, w, rx, Official::new(them))
    }

    #[test]
    fn joins_an_official_host() {
        let (us, them, ep, _w, rx, mut off) = official_pair();
        // The game sends before anything is connected: it waits, then goes.
        assert!(ep.send(them, b"join please", 2, 0));
        assert!(ep.send(them, b"hello on 7", 0, 7));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) && off.got.len() < 2 {
            off.step(us, &ep, &rx);
        }
        assert!(off.got.contains(&(us, 0, b"join please".to_vec())), "reliable packet reached them: {:?}", off.got);
        // Unreliable sent before the link existed is queued too.
        assert!(off.got.contains(&(us, 7, b"hello on 7".to_vec())));
        // And back.
        assert!(off.j.send(us, 1, true, b"welcome"));
        let start = Instant::now();
        let mut got = None;
        while start.elapsed() < Duration::from_secs(5) && got.is_none() {
            off.step(us, &ep, &rx);
            got = ep.read(1);
        }
        assert_eq!(got, Some((them, b"welcome".to_vec())));
        assert!(matches!(ep.state(them), Some((true, false, false, Some(_), _))));
    }

    #[test]
    fn official_player_joins_us() {
        let (us, them, ep, w, rx, mut off) = official_pair();
        // They start: their candidates reach us first.
        off.j.ensure(us, vec![off.sock.local_addr().unwrap()]);
        off.j.start(us);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) && !off.j.is_open(us) {
            off.step(us, &ep, &rx);
        }
        assert!(off.j.is_open(us), "session opened from their side");
        assert!(off.j.send(us, 0, false, b"state"));
        let start = Instant::now();
        let mut got = None;
        while start.elapsed() < Duration::from_secs(5) && got.is_none() {
            off.step(us, &ep, &rx);
            got = ep.read(0);
        }
        assert_eq!(got, Some((them, b"state".to_vec())));
        assert_eq!(w.requests.lock().unwrap().as_slice(), &[them], "P2PSessionRequest_t once");
        assert!(ep.send(them, b"ack", 2, 0));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) && off.got.is_empty() {
            off.step(us, &ep, &rx);
        }
        assert_eq!(off.got, vec![(us, 0, b"ack".to_vec())]);
    }

    #[test]
    fn bounds_channels_early_reliable_size_and_idx_overflow() {
        struct NoopOutside;
        impl Outside for NoopOutside {
            fn direct_peer_scope(&self, me: u64, peer: u64) -> Option<Scope> { privacy::synthetic_scope(me, peer) }
            fn signal(&self, _to: u64, _payload: Vec<u8>, _ticket: Ticket) {}
            fn session_request(&self, _from: u64) {}
            fn connect_failed(&self, _to: u64) {}
        }

        let me = 76561198000000021u64;
        let peer_id = 76561198000000022u64;
        let ep = Endpoint::start(me, Box::new(NoopOutside), false).unwrap();
        assert!(ep.admit_peer(peer_id).is_some());
        {
            let mut peers = ep.peers.lock().unwrap();
            let mut p = Peer::new();
            p.token = 99;
            peers.insert(peer_id, p);
        }
        let from: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        let make_reliable = |ch: i32, seq: u32, idx: u16, count: u16, payload: &[u8]| {
            let mut d = ep.header(RELIABLE, me, ep.peers.lock().unwrap()[&peer_id].receive_token);
            // Fix src to peer_id.
            d[5..13].copy_from_slice(&peer_id.to_le_bytes());
            d[13..21].copy_from_slice(&me.to_le_bytes());
            d.extend_from_slice(&ch.to_le_bytes());
            d.extend_from_slice(&seq.to_le_bytes());
            d.extend_from_slice(&idx.to_le_bytes());
            d.extend_from_slice(&count.to_le_bytes());
            d.extend_from_slice(payload);
            d
        };

        // 1. Channel count capped at <= 64.
        for ch in 0..80 {
            ep.on_datagram(&make_reliable(ch, 0, 0, 1, b"x"), from);
        }
        assert!(ep.peers.lock().unwrap()[&peer_id].channels.len() <= 64, "channels must be capped at 64");
        assert_eq!(ep.read(1), Some((peer_id, b"x".to_vec())));
        assert_eq!(ep.read(3), Some((peer_id, b"x".to_vec())));

        // 2. Out-of-order early queue capped at <= 512.
        for seq in 10..650u32 {
            ep.on_datagram(&make_reliable(0, seq, 0, 1, b"y"), from);
        }
        assert!(ep.peers.lock().unwrap()[&peer_id].channels[&0].early.len() <= 512, "early queue must be capped at 512");

        // 3. u16 idx + 1 overflow (idx = 65535, count = 65535) must not panic, and a valid packet on channel 3 still works.
        ep.on_datagram(&make_reliable(1, 1, u16::MAX, u16::MAX, b"z"), from);
        assert_eq!(ep.read(1), None);
        ep.on_datagram(&make_reliable(3, 1, 0, 1, b"ok"), from);
        assert_eq!(ep.read(3), Some((peer_id, b"ok".to_vec())));

        // 4. Incoming reliable reassembly > MAX_RELIABLE must not exceed MAX_RELIABLE or deliver.
        assert_eq!(ep.read(2), Some((peer_id, b"x".to_vec())));
        let chunk = vec![0xABu8; 1200];
        let total_frags = (MAX_RELIABLE / chunk.len()) as u16 + 10;
        for i in 0..total_frags {
            ep.on_datagram(&make_reliable(2, 1 + i as u32, i, total_frags, &chunk), from);
        }
        assert!(ep.peers.lock().unwrap()[&peer_id].channels[&2].assembling.len() <= MAX_RELIABLE);
        assert_eq!(ep.read(2), None);
    }
}
