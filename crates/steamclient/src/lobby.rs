//! ISteamMatchmaking: Steam lobbies through Aurora's connection to
//! Steam's matchmaking servers (the same lobbies players on the official
//! client see and join).
//!
//! The DLL keeps a cache of the lobbies the game knows about. Calls that
//! change something go to Aurora over the pipe; what Steam pushes back
//! (lobby data, members joining and leaving, chat) arrives through
//! [`start_events`], a thread that long-polls the app, and turns into the
//! callbacks a game expects (LobbyDataUpdate_t, LobbyChatUpdate_t, …).

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::ifaces::{This, copy_out, put, slice, text};
use crate::protocol::{FavoriteServer, GameEvent, Lobby, LobbyFilter, LobbyMember, Reply, Request};
use crate::state::{self, Bytes, lock};
use crate::vt::Fp;
use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    match name {
        "GetFavoriteGameCount" => f!(fav_count),
        "GetFavoriteGame" => f!(fav_get),
        "AddFavoriteGame" => f!(fav_add),
        "RemoveFavoriteGame" => f!(fav_remove),
        "RequestLobbyList" => f!(request_list),
        "AddRequestLobbyListStringFilter" => f!(filter_string),
        "AddRequestLobbyListNumericalFilter" => f!(filter_number),
        "AddRequestLobbyListNearValueFilter" => f!(filter_near),
        "AddRequestLobbyListFilterSlotsAvailable" => f!(filter_slots),
        "AddRequestLobbyListDistanceFilter" => f!(filter_distance),
        "AddRequestLobbyListResultCountFilter" => f!(filter_count),
        "GetLobbyByIndex" => f!(lobby_by_index),
        "CreateLobby" => f!(create),
        "JoinLobby" => f!(join),
        "LeaveLobby" => f!(leave),
        "InviteUserToLobby" => f!(invite),
        "GetNumLobbyMembers" => f!(num_members),
        "GetLobbyMemberByIndex" => f!(member_by_index),
        "GetLobbyData" => f!(get_data),
        "SetLobbyData" => f!(set_data),
        "GetLobbyDataCount" => f!(data_count),
        "GetLobbyDataByIndex" => f!(data_by_index),
        "DeleteLobbyData" => f!(delete_data),
        "GetLobbyMemberData" => f!(get_member_data),
        "SetLobbyMemberData" => f!(set_member_data),
        "SendLobbyChatMsg" => f!(send_chat),
        "GetLobbyChatEntry" => f!(chat_entry),
        "RequestLobbyData" => f!(request_data),
        "SetLobbyMemberLimit" => f!(set_limit),
        "GetLobbyMemberLimit" => f!(get_limit),
        "SetLobbyType" => f!(set_type),
        "SetLobbyJoinable" => f!(set_joinable),
        "GetLobbyOwner" => f!(owner),
        "SetLobbyOwner" => f!(set_owner),
        _ => None,
    }
}

/// Callback ids.
const LOBBY_ENTER: i32 = 504;
const LOBBY_DATA_UPDATE: i32 = 505;
const LOBBY_CHAT_UPDATE: i32 = 506;
const LOBBY_CHAT_MSG: i32 = 507;
const LOBBY_GAME_CREATED: i32 = 509;
const LOBBY_MATCH_LIST: i32 = 510;
const LOBBY_CREATED: i32 = 513;
const GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
const GAME_RICH_PRESENCE_JOIN_REQUESTED: i32 = 337;

use crate::protocol::SIGNAL_PREFIX;

// The accepted local Hello lifetime, not a transport or peer provenance claim.
type PollSession = (u32, u64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PollStamp {
    session: PollSession,
    lobby: (u64, u64),
}

fn poll_session(g: &state::Global) -> Option<PollSession> {
    // This is identity equality only. Leave all existing permission and
    // offline/compatibility decisions to their current consumers.
    g.stats_scope()
}

#[derive(Default)]
struct Lobbies {
    /// Connection lifetime and per-lobby barriers for replies already in flight.
    epoch: u64,
    revision: u64,
    list_request: u64,
    offline: bool,
    poll_session: Option<PollSession>,
    joining: HashSet<u64>,
    membership_requests: HashMap<u64, std::sync::Arc<Mutex<()>>>,
    lifecycle: HashMap<u64, (u64, bool)>, // last change, explicitly left
    known: HashMap<u64, Lobby>,
    joined: HashSet<u64>,
    list: Vec<u64>,
    filters: Vec<LobbyFilter>,
    count: i32,
    chat: HashMap<u64, Vec<(u64, Vec<u8>)>>,
    /// Bumped on every local change; a send carries the newest state only.
    generation: HashMap<(u64, bool), u64>,
    /// Data we changed that Steam hasn't confirmed yet: pushes of older
    /// state mustn't overwrite it.
    unsent: HashSet<(u64, bool)>,
    favorites: Vec<FavoriteServer>,
    favorites_fetched: Option<Instant>,
}

impl Lobbies {
    fn stamp(&self) -> (u64, u64) { (self.epoch, self.revision) }

    fn current(&self, stamp: (u64, u64), lobby: u64) -> bool {
        !self.offline && self.epoch == stamp.0
            && self.lifecycle.get(&lobby).is_none_or(|(rev, _)| *rev <= stamp.1)
    }

    fn accepts_push(&self, stamp: (u64, u64), lobby: u64) -> bool {
        self.current(stamp, lobby) && !self.lifecycle.get(&lobby).is_some_and(|(_, left)| *left)
    }

    fn membership_gate(&mut self, lobby: u64) -> std::sync::Arc<Mutex<()>> {
        self.membership_requests.entry(lobby).or_default().clone()
    }

    fn boundary(&mut self, lobby: u64, left: bool) {
        self.revision += 1;
        self.lifecycle.insert(lobby, (self.revision, left));
    }

    fn forget_lobby(&mut self, lobby: u64) -> bool {
        self.boundary(lobby, true);
        self.known.remove(&lobby);
        self.list.retain(|id| *id != lobby);
        self.chat.remove(&lobby);
        for member in [false, true] {
            self.unsent.remove(&(lobby, member));
            self.generation.remove(&(lobby, member));
        }
        let joining = self.joining.remove(&lobby);
        self.joined.remove(&lobby) || joining
    }

    fn connection(&mut self, online: bool) {
        if self.offline == online {
            let epoch = self.epoch + 1;
            *self = Self { epoch, offline: !online, poll_session: self.poll_session, ..Self::default() };
        }
    }

    fn begin_poll(&mut self, session: Option<PollSession>) -> Option<PollStamp> {
        if self.poll_session.is_some() && self.poll_session != session {
            // A known previous local session cannot donate its membership,
            // unsent edits or in-flight revision to a different Hello.
            *self = Self { epoch: self.epoch + 1, offline: self.offline, ..Self::default() };
        }
        self.poll_session = session;
        Some(PollStamp { session: session?, lobby: self.stamp() })
    }

    fn matches_poll(&self, stamp: PollStamp, current: Option<PollSession>) -> bool {
        current == Some(stamp.session) && self.poll_session == current && self.epoch == stamp.lobby.0
    }

    fn finish_poll(&mut self, before: PollStamp, current: Option<PollSession>) -> Option<PollStamp> {
        if !self.matches_poll(before, current) {
            return None;
        }
        // A successful same-session poll may itself establish reconnection.
        // Only this known local transition can restamp the returned events.
        self.connection(true);
        Some(PollStamp {
            session: before.session,
            lobby: if self.epoch == before.lobby.0 { before.lobby } else { self.stamp() },
        })
    }

    fn fail_poll(&mut self, before: PollStamp, current: Option<PollSession>) {
        if self.matches_poll(before, current) {
            self.connection(false);
        }
    }

    fn accepts_event(&self, stamp: PollStamp, current: Option<PollSession>) -> bool {
        !self.offline && self.matches_poll(stamp, current)
    }
}

static L: LazyLock<Mutex<Lobbies>> = LazyLock::new(Default::default);

/// Lock order: lobbies first, then the global state.
fn lobbies() -> MutexGuard<'static, Lobbies> {
    L.lock().unwrap_or_else(|e| e.into_inner())
}

fn me() -> u64 {
    lock().me()
}

/// Our SteamID while holding the lobby lock (lock order: lobbies, then state).
fn me_cached(_l: &Lobbies) -> u64 {
    lock().me()
}

fn post(callback: i32, data: Vec<u8>) {
    lock().post(callback, data);
}

fn data_update(lobby: u64, member: u64, ok: bool) -> Vec<u8> {
    let mut b = Bytes::new(24);
    b.u64(0, lobby).u64(8, member).u8(16, ok as u8);
    b.0
}

fn chat_update(lobby: u64, user: u64, state_change: u32) -> Vec<u8> {
    let mut b = Bytes::new(32);
    b.u64(0, lobby).u64(8, user).u64(16, user).u32(24, state_change);
    b.0
}

fn enter(lobby: u64, response: i32) -> Vec<u8> {
    // LobbyEnter_t: lobby, chat permissions, locked, EChatRoomEnterResponse.
    let mut b = Bytes::new(24);
    b.u64(0, lobby).u32(8, 0).u8(12, 0).u32(16, response as u32);
    b.0
}

fn find<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a String> {
    pairs.iter().find(|(k, _)| k == key).or_else(|| pairs.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))).map(|(_, v)| v)
}

fn set_pair(pairs: &mut Vec<(String, String)>, key: String, value: String) {
    match pairs.iter_mut().find(|(k, _)| *k == key) {
        Some(p) => p.1 = value,
        None => pairs.push((key, value)),
    }
}

// ------------------------------------------------------ favorites

fn refresh_favorites_if_needed() {
    let stale = lobbies()
        .favorites_fetched
        .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
    if !stale {
        return;
    }
    let favs = match crate::ipc::request(Request::FavoriteServers { history: false }) {
        Some(Reply::FavoriteServers { servers }) => servers,
        _ => return,
    };
    let mut l = lobbies();
    l.favorites = favs;
    l.favorites_fetched = Some(Instant::now());
}

extern "C" fn fav_count(_t: This) -> i32 {
    refresh_favorites_if_needed();
    lobbies().favorites.len() as i32
}

extern "C" fn fav_get(
    _t: This,
    game: i32,
    app_id: *mut u32,
    ip: *mut u32,
    conn_port: *mut u16,
    query_port: *mut u16,
    flags: *mut u32,
    last_played: *mut u32,
) -> bool {
    let Ok(idx) = usize::try_from(game) else {
        return false;
    };
    refresh_favorites_if_needed();
    let Some(entry) = lobbies().favorites.get(idx).cloned() else {
        return false;
    };
    put(app_id, entry.app_id);
    put(ip, entry.ip);
    put(conn_port, entry.conn_port);
    put(query_port, entry.query_port);
    put(flags, entry.flags);
    put(last_played, entry.last_played);
    true
}

extern "C" fn fav_add(
    _t: This,
    app_id: u32,
    ip: u32,
    conn_port: u16,
    query_port: u16,
    flags: u32,
    last_played: u32,
) -> i32 {
    let entry = FavoriteServer {
        app_id,
        ip,
        conn_port,
        query_port,
        flags,
        last_played,
    };
    let idx = {
        let mut l = lobbies();
        if let Some(pos) = l
            .favorites
            .iter()
            .position(|f| f.ip == ip && (f.query_port == query_port || f.conn_port == conn_port))
        {
            l.favorites[pos] = entry.clone();
            pos as i32
        } else {
            l.favorites.push(entry.clone());
            l.favorites_fetched = Some(Instant::now());
            (l.favorites.len() - 1) as i32
        }
    };
    std::thread::spawn(move || {
        crate::ipc::request(Request::FavoriteServerAdd(entry));
    });
    idx
}

extern "C" fn fav_remove(
    _t: This,
    app_id: u32,
    ip: u32,
    conn_port: u16,
    query_port: u16,
    flags: u32,
) -> bool {
    let had = {
        let mut l = lobbies();
        let before = l.favorites.len();
        l.favorites
            .retain(|f| !(f.ip == ip && (f.query_port == query_port || f.conn_port == conn_port)));
        l.favorites.len() < before
    };
    std::thread::spawn(move || {
        crate::ipc::request(Request::FavoriteServerRemove {
            app_id,
            ip,
            conn_port,
            query_port,
            flags,
        });
    });
    had
}

// ------------------------------------------------------------ searching

fn add_filter(f: LobbyFilter) {
    lobbies().filters.push(f);
}

extern "C" fn filter_string(_t: This, key: *const c_char, value: *const c_char, cmp: i32) {
    add_filter(LobbyFilter { key: unsafe { text(key) }, value: unsafe { text(value) }, cmp, kind: 0 });
}
extern "C" fn filter_number(_t: This, key: *const c_char, value: i32, cmp: i32) {
    add_filter(LobbyFilter { key: unsafe { text(key) }, value: value.to_string(), cmp, kind: 1 });
}
extern "C" fn filter_near(_t: This, key: *const c_char, value: i32) {
    add_filter(LobbyFilter { key: unsafe { text(key) }, value: value.to_string(), cmp: 0, kind: 3 });
}
extern "C" fn filter_slots(_t: This, slots: i32) {
    add_filter(LobbyFilter { key: String::new(), value: slots.to_string(), cmp: 0, kind: 2 });
}
extern "C" fn filter_distance(_t: This, distance: i32) {
    add_filter(LobbyFilter { key: String::new(), value: distance.to_string(), cmp: 0, kind: 4 });
}
extern "C" fn filter_count(_t: This, max: i32) {
    lobbies().count = max;
}

extern "C" fn request_list(_t: This) -> u64 {
    let (filters, count, stamp, request) = {
        let mut l = lobbies();
        l.list_request += 1;
        (std::mem::take(&mut l.filters), std::mem::take(&mut l.count), l.stamp(), l.list_request)
    };
    let call = lock().new_call();
    std::thread::spawn(move || {
        let found = match crate::ipc::request(Request::LobbyList { filters, count }) {
            Some(Reply::LobbyList { lobbies }) => lobbies,
            _ => Vec::new(),
        };
        crate::log!("lobby list: {} found", found.len());
        let mut l = lobbies();
        if l.offline || l.epoch != stamp.0 || l.list_request != request {
            lock().complete(call, LOBBY_MATCH_LIST, vec![0; 4], true);
            return;
        }
        let found: Vec<_> = found.into_iter().filter(|x| l.current(stamp, x.id)).collect();
        let n = found.len() as u32;
        l.list = found.iter().map(|x| x.id).collect();
        for x in found {
            // List responses omit members and must not overwrite a live joined snapshot.
            if !l.joined.contains(&x.id) { l.known.insert(x.id, x); }
        }
        let mut b = Bytes::new(4);
        b.u32(0, n);
        lock().complete(call, LOBBY_MATCH_LIST, b.0, false);
    });
    call
}

fn lobby_id_by_index(i: i32) -> u64 {
    lobbies().list.get(i.max(0) as usize).copied().unwrap_or(0)
}

#[cfg(windows)]
extern "C" fn lobby_by_index(_t: This, ret: *mut u64, i: i32) -> *mut u64 {
    put(ret, lobby_id_by_index(i));
    ret
}

#[cfg(unix)]
extern "C" fn lobby_by_index(_t: This, i: i32) -> crate::vt::CSteamID {
    crate::vt::CSteamID(lobby_id_by_index(i))
}

// ------------------------------------------------------ joining, leaving

extern "C" fn create(_t: This, kind: i32, max_members: i32) -> u64 {
    let stamp = lobbies().stamp();
    let call = lock().new_call();
    std::thread::spawn(move || {
        let (eresult, lobby) = match crate::ipc::request(Request::LobbyCreate { kind, max_members }) {
            Some(Reply::LobbyCreated { eresult, lobby }) => (eresult, lobby),
            _ => (state::RESULT_NO_CONNECTION, 0),
        };
        crate::log!("create lobby: {eresult} {lobby}");
        let ok = eresult == state::RESULT_OK && lobby != 0;
        let mut l = lobbies();
        if !l.current(stamp, lobby) {
            let mut failed = Bytes::new(16);
            failed.i32(0, state::RESULT_NO_CONNECTION);
            lock().complete(call, LOBBY_CREATED, failed.0, true);
            return;
        }
        if ok {
            let me = me_cached(&l);
            let name = lock().session.as_ref().map(|s| s.persona_name.clone()).unwrap_or_default();
            l.boundary(lobby, false);
            l.joined.insert(lobby);
            l.known.insert(
                lobby,
                Lobby { id: lobby, owner: me, kind, max_members, num_members: 1, members: vec![LobbyMember { steam_id: me, name, data: Vec::new() }], ..Default::default() },
            );
        }
        let mut b = Bytes::new(16);
        b.i32(0, eresult).u64(8, lobby);
        let mut g = lock();
        g.complete(call, LOBBY_CREATED, b.0.clone(), false);
        g.post(LOBBY_CREATED, b.0);
        if ok {
            g.post(LOBBY_ENTER, enter(lobby, 1));
            g.post(LOBBY_DATA_UPDATE, data_update(lobby, lobby, true));
        }
    });
    call
}

extern "C" fn join(_t: This, lobby: u64) -> u64 {
    let (stamp, gate) = {
        let mut l = lobbies();
        l.joining.insert(lobby);
        let left = l.lifecycle.get(&lobby).is_some_and(|(_, left)| *left);
        l.boundary(lobby, left);
        (l.stamp(), l.membership_gate(lobby))
    };
    let call = lock().new_call();
    std::thread::spawn(move || {
        let _request = gate.lock().unwrap_or_else(|e| e.into_inner());
        if !lobbies().current(stamp, lobby) {
            lock().complete(call, LOBBY_ENTER, enter(lobby, 5), true);
            return;
        }
        let (response, info) = match crate::ipc::request(Request::LobbyJoin { lobby }) {
            Some(Reply::LobbyJoined { response, lobby }) => (response, lobby),
            _ => (5, None),
        };
        crate::log!("join lobby {lobby}: {response}");
        let mut l = lobbies();
        if !l.current(stamp, lobby) {
            lock().complete(call, LOBBY_ENTER, enter(lobby, 5), true);
            return;
        }
        l.joining.remove(&lobby);
        if let Some(info) = info.filter(|_| response == 1) {
            l.boundary(lobby, false);
            l.joined.insert(lobby);
            l.known.insert(lobby, info);
        }
        let data = enter(lobby, response);
        let mut g = lock();
        g.complete(call, LOBBY_ENTER, data.clone(), false);
        g.post(LOBBY_ENTER, data);
        if response == 1 {
            g.post(LOBBY_DATA_UPDATE, data_update(lobby, lobby, true));
        }
    });
    call
}

extern "C" fn leave(_t: This, lobby: u64) {
    let (stamp, gate) = {
        let mut l = lobbies();
        if !l.forget_lobby(lobby) { return; }
        (l.stamp(), l.membership_gate(lobby))
    };
    std::thread::spawn(move || {
        let _request = gate.lock().unwrap_or_else(|e| e.into_inner());
        if lobbies().current(stamp, lobby) { crate::ipc::request(Request::LobbyLeave { lobby }); }
    });
    crate::p2p::left_lobby(lobby);
}

extern "C" fn invite(_t: This, lobby: u64, user: u64) -> bool {
    if !lobbies().joined.contains(&lobby) {
        return false;
    }
    std::thread::spawn(move || crate::ipc::request(Request::LobbyInvite { lobby, user }));
    true
}

extern "C" fn num_members(_t: This, lobby: u64) -> i32 {
    let l = lobbies();
    if !l.joined.contains(&lobby) {
        return 0;
    }
    l.known.get(&lobby).map(|x| x.members.len() as i32).unwrap_or(0)
}

fn lobby_member_id_by_index(lobby: u64, i: i32) -> u64 {
    lobbies().known.get(&lobby).and_then(|x| x.members.get(i.max(0) as usize)).map(|m| m.steam_id).unwrap_or(0)
}

#[cfg(windows)]
extern "C" fn member_by_index(_t: This, ret: *mut u64, lobby: u64, i: i32) -> *mut u64 {
    put(ret, lobby_member_id_by_index(lobby, i));
    ret
}

#[cfg(unix)]
extern "C" fn member_by_index(_t: This, lobby: u64, i: i32) -> crate::vt::CSteamID {
    crate::vt::CSteamID(lobby_member_id_by_index(lobby, i))
}

/// Lobbies the player is in (for P2P: who to reach).
pub fn members_of_joined() -> Vec<(u64, Vec<u64>)> {
    let l = lobbies();
    l.joined.iter().filter_map(|id| Some((*id, l.known.get(id)?.members.iter().map(|m| m.steam_id).collect()))).collect()
}

/// A player's name as Steam gave it with a lobby's members (how the
/// official client knows strangers' names in a game's lobby).
pub fn member_name(id: u64) -> Option<String> {
    let l = lobbies();
    l.known.values().flat_map(|x| x.members.iter()).find(|m| m.steam_id == id && !m.name.is_empty()).map(|m| m.name.clone())
}

// ------------------------------------------------------------- lobby data

extern "C" fn get_data(_t: This, lobby: u64, key: *const c_char) -> *const c_char {
    let k = unsafe { text(key) };
    let v = lobbies().known.get(&lobby).and_then(|x| find(&x.data, &k).cloned()).unwrap_or_default();
    lock().intern(&v)
}

/// Send the lobby's (or our member) data to Steam, newest state only.
fn send_data(lobby: u64, member: bool) {
    let (stamp, generation) = {
        let mut l = lobbies();
        if l.offline || !l.joined.contains(&lobby) { return; }
        let stamp = l.stamp();
        l.unsent.insert((lobby, member));
        let g = l.generation.entry((lobby, member)).or_insert(0);
        *g += 1;
        (stamp, *g)
    };
    std::thread::spawn(move || {
        // Games often set several keys in a row: send once.
        std::thread::sleep(std::time::Duration::from_millis(60));
        let me = me();
        let req = {
            let l = lobbies();
            if !l.current(stamp, lobby) || l.generation.get(&(lobby, member)) != Some(&generation) {
                return;
            }
            let Some(x) = l.known.get(&lobby) else { return };
            let data = if member { x.members.iter().find(|m| m.steam_id == me).map(|m| m.data.clone()).unwrap_or_default() } else { x.data.clone() };
            Request::LobbySetData { lobby, member, data, max_members: x.max_members, kind: x.kind, flags: x.flags }
        };
        let r = crate::ipc::request(req);
        crate::log!("lobby {lobby} data sent (member: {member}): {r:?}");
        let mut l = lobbies();
        if l.current(stamp, lobby) && l.generation.get(&(lobby, member)) == Some(&generation) {
            l.unsent.remove(&(lobby, member));
        }
    });
}

fn is_owner(l: &Lobbies, lobby: u64, me: u64) -> bool {
    l.joined.contains(&lobby) && l.known.get(&lobby).is_some_and(|x| x.owner == me)
}

extern "C" fn set_data(_t: This, lobby: u64, key: *const c_char, value: *const c_char) -> bool {
    let (k, v) = unsafe { (text(key), text(value)) };
    let me = me();
    {
        let mut l = lobbies();
        if !is_owner(&l, lobby, me) || k.is_empty() {
            return false;
        }
        let x = l.known.get_mut(&lobby).expect("owner implies known");
        if find(&x.data, &k) == Some(&v) {
            return true;
        }
        set_pair(&mut x.data, k, v);
    }
    send_data(lobby, false);
    post(LOBBY_DATA_UPDATE, data_update(lobby, lobby, true));
    true
}

extern "C" fn data_count(_t: This, lobby: u64) -> i32 {
    lobbies().known.get(&lobby).map(|x| x.data.len() as i32).unwrap_or(0)
}

extern "C" fn data_by_index(_t: This, lobby: u64, i: i32, key: *mut c_char, key_len: i32, value: *mut c_char, value_len: i32) -> bool {
    let Some((k, v)) = lobbies().known.get(&lobby).and_then(|x| x.data.get(i.max(0) as usize).cloned()) else { return false };
    copy_out(&k, key, key_len.max(0) as usize);
    copy_out(&v, value, value_len.max(0) as usize);
    true
}

extern "C" fn delete_data(_t: This, lobby: u64, key: *const c_char) -> bool {
    let k = unsafe { text(key) };
    let me = me();
    {
        let mut l = lobbies();
        if !is_owner(&l, lobby, me) {
            return false;
        }
        let x = l.known.get_mut(&lobby).expect("owner implies known");
        x.data.retain(|(kk, _)| *kk != k);
    }
    send_data(lobby, false);
    true
}

extern "C" fn get_member_data(_t: This, lobby: u64, user: u64, key: *const c_char) -> *const c_char {
    let k = unsafe { text(key) };
    let v = lobbies()
        .known
        .get(&lobby)
        .and_then(|x| x.members.iter().find(|m| m.steam_id == user))
        .and_then(|m| find(&m.data, &k).cloned())
        .unwrap_or_default();
    lock().intern(&v)
}

extern "C" fn set_member_data(_t: This, lobby: u64, key: *const c_char, value: *const c_char) {
    let (k, v) = unsafe { (text(key), text(value)) };
    let me = me();
    {
        let mut l = lobbies();
        if !l.joined.contains(&lobby) || k.is_empty() {
            return;
        }
        let Some(x) = l.known.get_mut(&lobby) else { return };
        let Some(m) = x.members.iter_mut().find(|m| m.steam_id == me) else { return };
        if find(&m.data, &k) == Some(&v) {
            return;
        }
        set_pair(&mut m.data, k, v);
    }
    send_data(lobby, true);
}

extern "C" fn request_data(_t: This, lobby: u64) -> bool {
    if lobby == 0 {
        return false;
    }
    {
        let mut l = lobbies();
        if l.offline { return false; }
        // An explicit browse may read this lobby again, without superseding
        // the queued Leave RPC or accepting polls older than the leave.
        if let Some((_, left)) = l.lifecycle.get_mut(&lobby) { *left = false; }
    }
    std::thread::spawn(move || crate::ipc::request(Request::LobbyRefresh { lobby }));
    true
}

extern "C" fn set_limit(_t: This, lobby: u64, max: i32) -> bool {
    change_settings(lobby, |x| x.max_members = max)
}
extern "C" fn get_limit(_t: This, lobby: u64) -> i32 {
    lobbies().known.get(&lobby).map(|x| x.max_members).unwrap_or(0)
}
extern "C" fn set_type(_t: This, lobby: u64, kind: i32) -> bool {
    change_settings(lobby, |x| x.kind = kind)
}
/// Not-joinable lobbies drop out of searches; Steam has no separate switch
/// for it in the matchmaking messages, so a hidden lobby type stands in.
extern "C" fn set_joinable(_t: This, lobby: u64, joinable: bool) -> bool {
    let me = me();
    let l = lobbies();
    if !is_owner(&l, lobby, me) {
        return false;
    }
    let _ = joinable;
    true
}
fn change_settings(lobby: u64, f: impl FnOnce(&mut Lobby)) -> bool {
    let me = me();
    {
        let mut l = lobbies();
        if !is_owner(&l, lobby, me) {
            return false;
        }
        f(l.known.get_mut(&lobby).expect("owner implies known"));
    }
    send_data(lobby, false);
    true
}

fn lobby_owner_id(lobby: u64) -> u64 {
    let l = lobbies();
    if l.joined.contains(&lobby) { l.known.get(&lobby).map(|x| x.owner).unwrap_or(0) } else { 0 }
}

#[cfg(windows)]
extern "C" fn owner(_t: This, ret: *mut u64, lobby: u64) -> *mut u64 {
    put(ret, lobby_owner_id(lobby));
    ret
}

#[cfg(unix)]
extern "C" fn owner(_t: This, lobby: u64) -> crate::vt::CSteamID {
    crate::vt::CSteamID(lobby_owner_id(lobby))
}

extern "C" fn set_owner(_t: This, lobby: u64, new_owner: u64) -> bool {
    let me = me();
    if !is_owner(&lobbies(), lobby, me) {
        return false;
    }
    std::thread::spawn(move || crate::ipc::request(Request::LobbySetOwner { lobby, owner: new_owner }));
    true
}

// ------------------------------------------------------------------ chat

extern "C" fn send_chat(_t: This, lobby: u64, data: *const u8, len: i32) -> bool {
    if len <= 0 || len > 4096 || !lobbies().joined.contains(&lobby) {
        return false;
    }
    let data = slice(data, len as usize).to_vec();
    std::thread::spawn(move || crate::ipc::request(Request::LobbyChat { lobby, data }));
    true
}

extern "C" fn chat_entry(_t: This, lobby: u64, id: i32, user: *mut u64, data: *mut u8, cap: i32, kind: *mut i32) -> i32 {
    let Some((sender, msg)) = lobbies().chat.get(&lobby).and_then(|c| c.get(id.max(0) as usize).cloned()) else { return 0 };
    put(user, sender);
    put(kind, 1); // k_EChatEntryTypeChatMsg
    let n = msg.len().min(cap.max(0) as usize);
    if !data.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(msg.as_ptr(), data, n) };
    }
    n as i32
}

// ---------------------------------------------------------------- events

/// Start the thread that waits for Steam's pushes (once per process).
pub fn start_events() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| loop {
            let before = {
                let mut l = lobbies();
                l.begin_poll(poll_session(&lock()))
            };
            let Some(before) = before else {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            };
            match crate::ipc::request(Request::Poll) {
                Some(Reply::Events { events }) => {
                    let stamp = {
                        let mut l = lobbies();
                        l.finish_poll(before, poll_session(&lock()))
                    };
                    if let Some(stamp) = stamp {
                        for e in events {
                            // Recheck each event; consuming an earlier one may
                            // overlap a subsequent local lifecycle boundary.
                            if !poll_event_current(stamp) { break; }
                            apply(e, stamp);
                        }
                    }
                }
                _ => {
                    let mut l = lobbies();
                    l.fail_poll(before, poll_session(&lock()));
                    drop(l);
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        });
    });
}

fn poll_event_current(stamp: PollStamp) -> bool {
    // Existing lock order; never hold either lock across a consumer or IPC.
    let l = lobbies();
    l.accepts_event(stamp, poll_session(&lock()))
}

fn apply(e: GameEvent, stamp: PollStamp) {
    if !poll_event_current(stamp) { return; }
    match e {
        GameEvent::LobbyData(new) => {
            let id = new.id;
            let mut changed_members = Vec::new();
            {
                let mut l = lobbies();
                let mut g = lock();
                if !l.accepts_event(stamp, poll_session(&g)) || !l.accepts_push(stamp.lobby, id) { return; }
                let old = l.known.remove(&id);
                let mut new = new;
                let me = g.me();
                if let Some(o) = &old {
                    // Our own changes still on their way win over older pushes.
                    if l.unsent.contains(&(id, false)) {
                        new.data = o.data.clone();
                        new.max_members = o.max_members;
                        new.kind = o.kind;
                    }
                    if l.unsent.contains(&(id, true)) {
                        if let (Some(mine), Some(slot)) = (o.members.iter().find(|m| m.steam_id == me), new.members.iter_mut().find(|m| m.steam_id == me)) {
                            slot.data = mine.data.clone();
                        }
                    }
                }
                if new.members.is_empty() {
                    // Not a member: keep what we had.
                    if let Some(o) = &old {
                        new.members = o.members.clone();
                    }
                } else if let Some(o) = &old {
                    for m in &new.members {
                        if o.members.iter().find(|x| x.steam_id == m.steam_id).map(|x| &x.data) != Some(&m.data) {
                            changed_members.push(m.steam_id);
                        }
                    }
                }
                l.known.insert(id, new);
                g.post(LOBBY_DATA_UPDATE, data_update(id, id, true));
                for m in changed_members {
                    g.post(LOBBY_DATA_UPDATE, data_update(id, m, true));
                }
            }
            if poll_event_current(stamp) { crate::p2p::lobby_changed(id); }
        }
        GameEvent::LobbyMember { lobby, user, name, joined } => {
            {
                let mut l = lobbies();
                let mut g = lock();
                if !l.accepts_event(stamp, poll_session(&g)) || !l.accepts_push(stamp.lobby, lobby) || !l.joined.contains(&lobby) { return; }
                if let Some(x) = l.known.get_mut(&lobby) {
                    x.members.retain(|m| m.steam_id != user);
                    if joined {
                        x.members.push(LobbyMember { steam_id: user, name, data: Vec::new() });
                    }
                    x.num_members = x.members.len() as i32;
                }
                // EChatMemberStateChange: 1 entered, 2 left.
                g.post(LOBBY_CHAT_UPDATE, chat_update(lobby, user, if joined { 1 } else { 2 }));
            }
            if poll_event_current(stamp) { crate::p2p::lobby_changed(lobby); }
        }
        GameEvent::LobbyChat { lobby, sender, data } => {
            let mut l = lobbies();
            let mut g = lock();
            if !l.accepts_event(stamp, poll_session(&g)) || !l.accepts_push(stamp.lobby, lobby) || !l.joined.contains(&lobby) { return; }
            if let Some(payload) = data.strip_prefix(SIGNAL_PREFIX) {
                drop(g);
                drop(l);
                if poll_event_current(stamp) { crate::p2p::signal(sender, payload); }
                return;
            }
            let id = {
                let c = l.chat.entry(lobby).or_default();
                c.push((sender, data));
                (c.len() - 1) as u32
            };
            let mut b = Bytes::new(24);
            b.u64(0, lobby).u64(8, sender).u8(16, 1).u32(20, id);
            g.post(LOBBY_CHAT_MSG, b.0);
        }
        GameEvent::LobbyGameServer { lobby, ip, port, server } => {
            let l = lobbies();
            let mut g = lock();
            if !l.accepts_event(stamp, poll_session(&g)) || !l.accepts_push(stamp.lobby, lobby) || !l.joined.contains(&lobby) { return; }
            let mut b = Bytes::new(24);
            b.u64(0, lobby).u64(8, server).u32(16, ip).u32(20, port as u32);
            g.post(LOBBY_GAME_CREATED, b.0);
        }
        GameEvent::Signal { from, data } => {
            if poll_event_current(stamp) { crate::p2p::signal(from, &data); }
        }
        GameEvent::Rendezvous { from, data } => {
            if poll_event_current(stamp) { crate::sns::rendezvous(from, &data); }
        }
        GameEvent::JoinRequested { lobby, friend, connect } => {
            crate::log!("join requested: lobby {lobby}, connect {connect:?}");
            let l = lobbies();
            let mut g = lock();
            if !l.accepts_event(stamp, poll_session(&g)) { return; }
            if lobby != 0 {
                // GameLobbyJoinRequested_t: lobby, friend.
                let mut b = Bytes::new(16);
                b.u64(0, lobby).u64(8, friend);
                g.post(GAME_LOBBY_JOIN_REQUESTED, b.0);
            } else {
                // GameRichPresenceJoinRequested_t: friend, connect[256].
                let mut b = Bytes::new(264);
                b.u64(0, friend).str(8, 256, &connect);
                g.post(GAME_RICH_PRESENCE_JOIN_REQUESTED, b.0);
            }
        }
        GameEvent::GamepadTextInputDismissed { request_id, app_id, submitted, text } => {
            crate::ifaces::finish_gamepad_text_input(
                request_id,
                app_id,
                submitted,
                submitted.then_some(text.as_str()),
            );
        }
        GameEvent::FloatingGamepadTextInputDismissed { request_id } => {
            let _ = crate::ifaces::finish_floating_gamepad_text_input(request_id);
        }
        GameEvent::GameOverlayActivated { active, user_initiated, app_id } => {
            let l = lobbies();
            let mut g = lock();
            post_overlay_activation(&l, &mut g, stamp, active, user_initiated, app_id);
        }
    }
}

fn post_overlay_activation(l: &Lobbies, g: &mut state::Global, stamp: PollStamp,
    active: bool, user_initiated: bool, app_id: u32) {
    if !l.accepts_event(stamp, poll_session(g)) { return; }
    let resolved = if app_id != 0 { app_id } else { g.app_id() };
    g.post(
        crate::state::cb::GAME_OVERLAY_ACTIVATED,
        crate::state::game_overlay_activated(active, user_initiated, resolved),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g14_lobby_reconnect_clears_stale_unsent_and_rejects_old_generation_updates() {
        let mut l = Lobbies::default();
        let id = 71;
        for disconnect in [false, true] {
            l.joined.insert(id);
            l.known.insert(id, Lobby { id, ..Default::default() });
            l.chat.insert(id, vec![(12, vec![42])]);
            l.unsent.insert((id, false));
            l.generation.insert((id, false), 1);
            let before = l.stamp();
            assert!(l.accepts_push(before, id));
            if disconnect {
                l.connection(false);
                assert!(!l.accepts_push(l.stamp(), id));
                l.connection(true);
            } else {
                assert!(l.forget_lobby(id));
                assert!(!l.accepts_push(l.stamp(), id));
            }
            assert!(!l.joined.contains(&id) && !l.known.contains_key(&id));
            assert!(l.unsent.is_empty() && l.chat.is_empty() && l.generation.is_empty());
            l.boundary(id, false); // Same lobby ID on a new membership.
            assert!(!l.accepts_push(before, id));
            assert!(l.accepts_push(l.stamp(), id));
        }
    }

    #[test]
    fn w52_poll_rejects_locally_stale_session_and_connection_without_relabeling() {
        let a = (7, 101, 3);
        let mut l = Lobbies::default();
        let first = l.begin_poll(Some(a)).unwrap();
        assert_eq!(l.finish_poll(first, Some(a)), Some(first));
        assert!(l.accepts_event(first, Some(a)));

        for changed in [Some((8, 101, 3)), Some((7, 102, 3)), Some((7, 101, 4)), None] {
            let mut local = Lobbies::default();
            let old = local.begin_poll(Some(a)).unwrap();
            local.joined.insert(71);
            assert_eq!(local.finish_poll(old, changed), None);
            assert!(!local.accepts_event(old, changed));
            local.fail_poll(old, changed);
            assert!(!local.offline); // Old failure cannot mark the new session down.
            let new = local.begin_poll(changed);
            assert!(local.joined.is_empty());
            if let Some(new) = new {
                assert!(local.finish_poll(new, changed).is_some());
                assert!(!local.accepts_event(old, changed));
            }
        }

        l.fail_poll(first, Some(a));
        assert!(l.offline);
        let retry = l.begin_poll(Some(a)).unwrap();
        assert_eq!(l.finish_poll(first, Some(a)), None);
        let reconnected = l.finish_poll(retry, Some(a)).unwrap();
        assert_ne!(retry.lobby.0, reconnected.lobby.0);
        assert!(l.accepts_event(reconnected, Some(a)));
        assert!(!l.accepts_event(first, Some(a)));
        assert!(!l.accepts_event(reconnected, Some((7, 101, 4))));
    }

    #[test]
    fn w52_poll_keeps_same_session_local_membership_revision() {
        let a = (7, 101, 3);
        let mut l = Lobbies::default();
        let before = l.begin_poll(Some(a)).unwrap();
        l.boundary(71, true);
        let after = l.finish_poll(before, Some(a)).unwrap();
        assert_eq!(after, before);
        assert!(l.accepts_event(after, Some(a)));
        assert!(!l.accepts_push(after.lobby, 71));
        assert!(l.accepts_push(after.lobby, 72));
        assert_eq!(l.begin_poll(Some(a)).unwrap().lobby, l.stamp());
    }

    #[test]
    fn callback_sizes() {
        assert_eq!(data_update(1, 2, true).len(), 24);
        assert_eq!(chat_update(1, 2, 1).len(), 32);
        assert_eq!(enter(1, 1)[16], 1);
    }

    #[test]
    fn keys_match_like_steam() {
        let mut pairs = vec![("Name".to_string(), "a".to_string())];
        assert_eq!(find(&pairs, "name").map(String::as_str), Some("a"));
        set_pair(&mut pairs, "Name".into(), "b".into());
        assert_eq!(pairs.len(), 1);
    }

    #[test]
    fn apply_posts_game_overlay_activated_callback() {
        let mut g = state::Global::default();
        g.session = Some(crate::protocol::Session { app_id: 553420, steam_id: 7, ..Default::default() });
        g.stats.session_epoch = 11;
        let mut l = Lobbies::default();
        let stamp = l.begin_poll(poll_session(&g)).unwrap();
        let stamp = l.finish_poll(stamp, poll_session(&g)).unwrap();
        post_overlay_activation(&l, &mut g, stamp, true, true, 553420);
        let payload = {
            let pos = g
                .queue
                .iter()
                .rposition(|(k, _)| *k == crate::state::cb::GAME_OVERLAY_ACTIVATED)
                .expect("GameOverlayActivated_t queued");
            g.queue.remove(pos).unwrap().1
        };
        assert_eq!(payload.len(), 12);
        assert_eq!(payload[0], 1);
        assert_eq!(payload[1], 1);
        assert_eq!(u32::from_le_bytes(payload[4..8].try_into().unwrap()), 553420);
        g.stats.session_epoch += 1; // same app/owner, a different accepted Hello
        post_overlay_activation(&l, &mut g, stamp, true, true, 553420);
        assert!(g.queue.is_empty());
    }
}
