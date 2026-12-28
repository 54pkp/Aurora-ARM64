//! Everything the DLL remembers: the session from Aurora, queued
//! callbacks, finished API calls, stats and achievements.

use crate::protocol::{Achievement, Reply, Request, Session, Stat, Stats};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString, c_char};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Instant;

/// Callback ids (k_iCallback values) used here.
pub mod cb {
    pub const GAME_OVERLAY_ACTIVATED: i32 = 331;
    pub const API_CALL_COMPLETED: i32 = 703;
    pub const GAMEPAD_TEXT_INPUT_DISMISSED: i32 = 714;
    pub const FLOATING_GAMEPAD_TEXT_INPUT_DISMISSED: i32 = 738;
    pub const USER_STATS_RECEIVED: i32 = 1101;
    pub const USER_STATS_STORED: i32 = 1102;
    pub const USER_ACHIEVEMENT_STORED: i32 = 1103;
    pub const NUMBER_OF_CURRENT_PLAYERS: i32 = 1107;
    pub const LEADERBOARD_UGC_SET: i32 = 1111;
    pub const GLOBAL_STATS_RECEIVED: i32 = 1112;
    pub const ENCRYPTED_APP_TICKET_RESPONSE: i32 = 154;
    pub const VALIDATE_AUTH_TICKET_RESPONSE: i32 = 143;
    pub const GET_AUTH_SESSION_TICKET_RESPONSE: i32 = 163;
    pub const GET_TICKET_FOR_WEB_API_RESPONSE: i32 = 168;
    pub const REMOTE_STORAGE_FILE_SHARE_RESULT: i32 = 1307;
    pub const REMOTE_STORAGE_FILE_WRITE_ASYNC_COMPLETE: i32 = 1331;
    pub const REMOTE_STORAGE_FILE_READ_ASYNC_COMPLETE: i32 = 1332;
    pub const HTML_BROWSER_READY: i32 = 4501;
    pub const HTML_CLOSE_BROWSER: i32 = 4504;
    pub const HTML_URL_CHANGED: i32 = 4505;
    pub const HTML_FINISHED_REQUEST: i32 = 4506;
    pub const HTML_START_REQUEST: i32 = 4513;
}

pub const RESULT_OK: i32 = 1;
pub const RESULT_FAIL: i32 = 2;
pub const RESULT_NO_CONNECTION: i32 = 3;
pub const RESULT_FILE_NOT_FOUND: i32 = 9;

pub struct Call {
    pub callback: i32,
    pub data: Vec<u8>,
    pub failed: bool,
}

pub struct StatEntry {
    pub def: Stat,
    pub value: u32,
    /// Value Steam has (last loaded or stored).
    pub stored: u32,
    /// Amount of observed game time represented by this in-process AVGRATE.
    pub avg_weight: f64,
}

pub struct AchEntry {
    pub def: Achievement,
    pub unlocked: bool,
    pub time: u32,
    /// Unlocked state Steam has.
    pub stored: bool,
}

#[derive(Default)]
pub struct StatsState {
    // Generation of the accepted Hello. App/user alone cannot distinguish a
    // relaunch of the same game/account from an old in-flight IPC request.
    pub session_epoch: u64,
    pub refresh_ticket: Option<u64>,
    pub user_reads: HashMap<u64, u64>,
    pub loaded: bool,
    pub crc: u32,
    pub stats: Vec<StatEntry>,
    pub achs: Vec<AchEntry>,
    pub storing: bool,
    pub store_again: bool,
    pub reset: bool,
}

impl StatsState {
    pub fn clean_for_refresh(&self) -> bool {
        !self.storing && !self.store_again && !self.reset && self.stats.iter().all(|s| s.value == s.stored)
    }

    pub fn load(&mut self, s: &Stats) {
        self.loaded = true;
        self.storing = false;
        self.store_again = false;
        self.reset = false;
        self.crc = s.crc;
        self.stats = s.stats.iter().map(|d| StatEntry {
            def: d.clone(), value: d.value, stored: d.value,
            avg_weight: if d.kind == 3 && d.value != d.default { d.avg_window.unwrap_or(0.0) } else { 0.0 },
        }).collect();
        let mut names = HashSet::new();
        let mut bits = HashSet::new();
        let ordinary: HashSet<_> = self.stats.iter().filter(|s| !matches!(s.def.kind, 4 | 5))
            .map(|s| s.def.id).collect();
        self.achs = s.achievements.iter().filter_map(|a| {
            // APIs address an unlock by name, Steam persists it by (block, bit).
            // Duplicate or invalid definitions must not create duplicate receipts.
            let name = a.name.to_ascii_lowercase();
            if a.bit >= 32 || name.trim().is_empty() || names.contains(&name) || bits.contains(&(a.block, a.bit))
                || ordinary.contains(&a.block) { return None; }
            names.insert(name);
            bits.insert((a.block, a.bit));
            Some(AchEntry { def: a.clone(), unlocked: a.unlocked, time: a.unlock_time, stored: a.unlocked })
        }).collect();
        // Every accepted achievement needs its block stat to set bits in.
        for a in self.achs.iter().map(|entry| &entry.def) {
            if !self.stats.iter().any(|x| x.def.id == a.block) {
                let def = Stat { id: a.block, name: String::new(), kind: 4, ..Default::default() };
                self.stats.push(StatEntry { def, value: 0, stored: 0, avg_weight: 0.0 });
            }
        }
        for a in self.achs.iter().map(|entry| &entry.def).filter(|a| a.unlocked) {
            if let Some(b) = self.stats.iter_mut().find(|x| x.def.id == a.block) {
                let mask = 1u32.checked_shl(a.bit).unwrap_or(0);
                b.value |= mask;
                b.stored |= mask;
            }
        }
    }

    pub fn stat(&mut self, name: &str) -> Option<&mut StatEntry> {
        let i = self
            .stats
            .iter()
            .position(|s| s.def.kind != 4 && s.def.name == name)
            .or_else(|| self.stats.iter().position(|s| s.def.kind != 4 && s.def.name.eq_ignore_ascii_case(name)))?;
        self.stats.get_mut(i)
    }

    pub fn ach(&self, name: &str) -> Option<usize> {
        self.achs.iter().position(|a| a.def.name == name).or_else(|| self.achs.iter().position(|a| a.def.name.eq_ignore_ascii_case(name)))
    }

    /// Set or clear an achievement, keeping its block stat in step.
    pub fn set_ach(&mut self, i: usize, on: bool) {
        let (block, bit) = (self.achs[i].def.block, self.achs[i].def.bit);
        self.achs[i].unlocked = on;
        if on && self.achs[i].time == 0 {
            self.achs[i].time = now();
        }
        if !on {
            self.achs[i].time = 0;
        }
        if let Some(b) = self.stats.iter_mut().find(|s| s.def.id == block) {
            let mask = 1u32.checked_shl(bit).unwrap_or(0);
            if on { b.value |= mask } else { b.value &= !mask }
        }
    }
}

/// State for `ISteamUtils::ShowGamepadTextInput` / `ShowFloatingGamepadTextInput`.
#[derive(Debug, Default, Clone)]
pub struct GamepadTextInputState {
    pub active: bool,
    pub floating_active: bool,
    pub next_request_id: u64,
    pub modal_request_id: Option<u64>,
    pub floating_request_id: Option<u64>,
    pub input_mode: i32,
    pub line_mode: i32,
    pub description: String,
    pub max_chars: u32,
    /// Original text passed by the game; preserved untouched on cancel.
    pub original_text: String,
    /// Last confirmed UTF-8 text (only valid when `submitted` is true).
    pub submitted_text: Option<String>,
    pub submitted: bool,
    /// Clear `submitted_text` on the next `Steam_BGetCallback` after
    /// `Steam_FreeLastCallback` releases `GamepadTextInputDismissed_t`.
    pub awaiting_callback_clear: bool,
}

impl GamepadTextInputState {
    pub fn alloc_request_id(&mut self) -> u64 {
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        self.next_request_id
    }

    pub fn begin_modal(
        &mut self,
        request_id: u64,
        input_mode: i32,
        line_mode: i32,
        description: String,
        max_chars: u32,
        original_text: String,
    ) {
        self.active = true;
        self.modal_request_id = Some(request_id);
        self.input_mode = input_mode;
        self.line_mode = line_mode;
        self.description = description;
        self.max_chars = max_chars;
        self.original_text = original_text;
        self.submitted = false;
        self.submitted_text = None;
        self.awaiting_callback_clear = false;
    }

    pub fn begin_floating(&mut self, request_id: u64) {
        self.floating_active = true;
        self.floating_request_id = Some(request_id);
    }

    pub fn abort_modal(&mut self, request_id: u64) {
        if self.modal_request_id == Some(request_id) {
            self.active = false;
            self.modal_request_id = None;
            self.submitted = false;
            self.submitted_text = None;
            self.awaiting_callback_clear = false;
        }
    }

    pub fn abort_floating(&mut self, request_id: u64) {
        if self.floating_request_id == Some(request_id) {
            self.floating_active = false;
            self.floating_request_id = None;
        }
    }

    /// Finish the active modal text input session.
    ///
    /// On submit (`submitted = true`), clamps `entered` to `max_chars` Unicode
    /// scalar values (when non-zero), strips interior NULs, and returns
    /// `(true, utf8_byte_len_with_nul)`.
    /// On cancel (`submitted = false`), preserves `original_text` untouched,
    /// clears `submitted_text`, and returns `(false, 0)`.
    pub fn complete_modal(&mut self, submitted: bool, entered: Option<&str>) -> (bool, u32) {
        self.active = false;
        self.modal_request_id = None;
        if submitted {
            let raw = entered.unwrap_or(&self.original_text);
            let mut clean = String::with_capacity(raw.len());
            let limit = if self.max_chars == 0 { usize::MAX } else { self.max_chars as usize };
            for ch in raw.chars().filter(|&c| c != '\0').take(limit) {
                clean.push(ch);
            }
            let len_with_nul = clean.len().saturating_add(1).min(u32::MAX as usize) as u32;
            self.submitted_text = Some(clean);
            self.submitted = true;
            self.awaiting_callback_clear = true;
            (true, len_with_nul)
        } else {
            self.submitted = false;
            self.submitted_text = None;
            self.awaiting_callback_clear = false;
            (false, 0)
        }
    }

    pub fn clear_submitted(&mut self) {
        self.submitted = false;
        self.submitted_text = None;
        self.awaiting_callback_clear = false;
    }

    /// UTF-8 byte length including NUL terminator, or `0` when not submitted.
    pub fn entered_text_len(&self) -> u32 {
        if !self.submitted {
            return 0;
        }
        self.submitted_text
            .as_ref()
            .map_or(0, |s| s.len().saturating_add(1).min(u32::MAX as usize) as u32)
    }

    pub fn entered_text(&self) -> Option<&str> {
        self.submitted.then_some(()).and(self.submitted_text.as_deref())
    }
}

/// `GamepadTextInputDismissed_t` (k_iCallback = 714):
/// `bool m_bSubmitted` (0), 3 bytes pad, `uint32 m_unSubmittedText` (4), `AppId_t m_unAppID` (8).
pub fn gamepad_text_input_dismissed(submitted: bool, submitted_len: u32, app_id: u32) -> Vec<u8> {
    let mut b = Bytes::new(12);
    b.u8(0, submitted as u8)
        .u32(4, if submitted { submitted_len } else { 0 })
        .u32(8, app_id);
    b.0
}

/// `GameOverlayActivated_t` (k_iCallback = 331):
/// `uint8 m_bActive` (0), `bool m_bUserInitiated` (1), 2 bytes pad,
/// `AppId_t m_nAppID` (4), `uint32 m_dwOverlayPID` (8).
pub fn game_overlay_activated(active: bool, user_initiated: bool, app_id: u32) -> Vec<u8> {
    let mut b = Bytes::new(12);
    b.u8(0, active as u8)
        .u8(1, user_initiated as u8)
        .u32(4, app_id)
        .u32(8, 0);
    b.0
}

pub struct Global {
    pub session: Option<Session>,
    pub hello_attempts: u8,
    pub started: Instant,
    pub queue: VecDeque<(i32, Vec<u8>)>,
    pub current: Option<Vec<u8>>,
    pub calls: HashMap<u64, Call>,
    pub next_call: u64,
    pub stats: StatsState,
    pub other_stats: HashMap<u64, Stats>,
    pub rich: Vec<(String, String)>,
    strings: HashSet<Box<CStr>>,
    pub streams: HashMap<u64, (String, Vec<u8>)>,
    pub next_handle: u64,
    pub read_results: HashMap<u64, Vec<u8>>,
    pub files: Vec<(CString, i32)>,
    /// Our auth tickets: handle -> CRC.
    pub tickets: HashMap<u32, u32>,
    pub encrypted_ticket: Option<Vec<u8>>,
    pub gamepad_text: GamepadTextInputState,
}

impl Default for Global {
    fn default() -> Self {
        Self {
            session: None,
            hello_attempts: 0,
            started: Instant::now(),
            queue: VecDeque::new(),
            current: None,
            calls: HashMap::new(),
            next_call: 1,
            stats: StatsState::default(),
            other_stats: HashMap::new(),
            rich: Vec::new(),
            strings: HashSet::new(),
            streams: HashMap::new(),
            next_handle: 1,
            read_results: HashMap::new(),
            files: Vec::new(),
            tickets: HashMap::new(),
            encrypted_ticket: None,
            gamepad_text: GamepadTextInputState::default(),
        }
    }
}

static G: LazyLock<Mutex<Global>> = LazyLock::new(|| Mutex::new(Global::default()));

pub fn lock() -> MutexGuard<'static, Global> {
    G.lock().unwrap_or_else(|e| e.into_inner())
}

mod network_privacy;

/// A restriction on the existing managed direct-peer policy, not a transport
/// authorization of its own. Callers must retain their current route, game,
/// system and peer authorization checks. Does not initiate IPC or acquire any
/// transport lock; if G is already held, this reads as denied without waiting.
pub(crate) fn permits_direct_peer(me: u64, peer: u64) -> bool {
    direct_peer_scope(me, peer).is_some()
}

/// The same restrictive decision plus its accepted Hello (app, owner, epoch).
/// Async routes may retain the tuple and recheck it at their existing send
/// boundary; a mismatched or unavailable scope is not authorization.
pub(crate) fn direct_peer_scope(me: u64, peer: u64) -> Option<(u32, u64, u64)> {
    network_privacy::direct_peer_scope_in(&G, me, peer)
}

#[cfg(test)]
pub(crate) static TEST_SESSION_LOCK: Mutex<()> = Mutex::new(());

type Task = Box<dyn FnOnce() + Send>;
static LATER: Mutex<Vec<Task>> = Mutex::new(Vec::new());

/// Run `f` on the game's thread during its next SteamAPI_RunCallbacks (for
/// calls into the game's own objects, like Steam's client makes them).
pub fn on_game_thread(f: impl FnOnce() + Send + 'static) {
    LATER.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(f));
}

/// Run what [`on_game_thread`] queued (no lock is held while they run).
pub fn run_game_thread_tasks() {
    lock().clear_submitted_text_after_callback();
    loop {
        let tasks = std::mem::take(&mut *LATER.lock().unwrap_or_else(|e| e.into_inner()));
        if tasks.is_empty() {
            break;
        }
        for t in tasks {
            t();
        }
    }
}

pub fn now() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0)
}

impl Global {
    /// A NUL-terminated copy that stays valid for the life of the process
    /// (Steam's string getters return pointers the game may keep).
    pub fn intern(&mut self, s: &str) -> *const c_char {
        let c = CString::new(s.replace('\0', "")).unwrap_or_default();
        if let Some(existing) = self.strings.get(c.as_c_str()) {
            return existing.as_ptr();
        }
        let boxed: Box<CStr> = c.into_boxed_c_str();
        let p = boxed.as_ptr();
        self.strings.insert(boxed);
        p
    }

    pub fn post(&mut self, callback: i32, data: Vec<u8>) {
        self.queue.push_back((callback, data));
    }

    pub fn new_call(&mut self) -> u64 {
        let id = self.next_call;
        self.next_call += 1;
        id
    }

    /// Finish an API call: store its result and announce it with
    /// SteamAPICallCompleted_t, which steam_api turns into the game's
    /// CCallResult.
    pub fn complete(&mut self, call: u64, callback: i32, data: Vec<u8>, failed: bool) {
        let mut done = Bytes::new(16);
        done.u64(0, call).i32(8, callback).u32(12, data.len() as u32);
        self.calls.insert(call, Call { callback, data, failed });
        self.post(cb::API_CALL_COMPLETED, done.0);
    }

    /// Start and immediately finish a call.
    pub fn call_now(&mut self, callback: i32, data: Vec<u8>) -> u64 {
        let id = self.new_call();
        self.complete(id, callback, data, false);
        id
    }

    pub fn app_id(&self) -> u32 {
        self.session.as_ref().map(|s| s.app_id).filter(|a| *a != 0).unwrap_or_else(env_app_id)
    }

    pub fn stats_scope(&self) -> Option<(u32, u64, u64)> {
        self.session.as_ref().map(|s| (s.app_id, s.steam_id, self.stats.session_epoch))
    }

    pub fn me(&self) -> u64 {
        self.session.as_ref().map(|s| s.steam_id).unwrap_or(0)
    }

    /// Clear `gamepad_text.submitted_text` once `GamepadTextInputDismissed_t`
    /// has been popped and released by `Steam_FreeLastCallback` (`current = None`).
    pub fn clear_submitted_text_after_callback(&mut self) {
        if self.gamepad_text.awaiting_callback_clear
            && self.current.is_none()
            && !self.queue.iter().any(|(cb_id, _)| *cb_id == cb::GAMEPAD_TEXT_INPUT_DISMISSED)
        {
            self.gamepad_text.clear_submitted();
        }
    }
}

const MAX_HELLO_ATTEMPTS: u8 = 3;

fn parse_nonzero_app_id(raw: &str) -> Option<u32> {
    raw.split_whitespace().next()?.parse::<u32>().ok().filter(|&id| id != 0)
}

fn resolve_app_id_with(
    env_get: impl Fn(&str) -> Option<String>,
    appid_files: &[std::path::PathBuf],
) -> u32 {
    for key in ["SteamAppId", "SteamGameId", "STEAM_COMPAT_APP_ID"] {
        if let Some(id) = env_get(key).as_deref().and_then(parse_nonzero_app_id) {
            return id;
        }
    }
    for path in appid_files {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Some(id) = parse_nonzero_app_id(&text)
        {
            return id;
        }
    }
    0
}

pub fn env_app_id() -> u32 {
    let mut files = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        files.push(cwd.join("steam_appid.txt"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("steam_appid.txt");
        if !files.contains(&candidate) {
            files.push(candidate);
        }
    }
    resolve_app_id_with(|k| std::env::var(k).ok(), &files)
}

/// Talk to Aurora once: load who's signed in and the game's stats.
/// Returns whether a session exists. Never called with the lock held.
/// Allows bounded retries on transient startup IPC failures so a single
/// Wine/FEX loopback race does not permanently fail `SteamAPI_Init()`.
pub fn ensure_session() -> bool {
    {
        let g = lock();
        if g.session.is_some() {
            return true;
        }
        if g.hello_attempts >= MAX_HELLO_ATTEMPTS {
            return false;
        }
    }
    let hello_started = Instant::now();
    let reply = crate::ipc::request(Request::Hello);
    let hello_ms = hello_started.elapsed().as_millis();
    let mode = if cfg!(feature = "odin-standalone") { "odin-standalone" } else { "default" };
    let mut g = lock();
    if g.session.is_some() {
        return true;
    }
    g.hello_attempts = g.hello_attempts.saturating_add(1);
    match reply {
        Some(Reply::Hello(s)) => {
            let (app, me, ok) = (s.app_id, s.steam_id, s.stats.is_some());
            let stats_count = s.stats.as_ref().map(|x| x.stats.len()).unwrap_or(0);
            let session_epoch = g.new_call();
            g.stats = StatsState { session_epoch, ..Default::default() };
            g.other_stats.clear();
            if let Some(stats) = &s.stats {
                g.stats.load(stats);
            }
            let mut s = *s;
            s.install_dir = host_path(&s.install_dir);
            s.steam_root = host_path(&s.steam_root);
            crate::logfile::debug_ipc(format_args!(
                "Hello ack: mode={mode} app_id={app} steam_id={me} attempt={} latency_ms={hello_ms} stats={stats_count} install_dir={} steam_root={}",
                g.hello_attempts, s.install_dir, s.steam_root
            ));
            g.session = Some(s);
            crate::lobby::start_events();
            g.post(cb::USER_STATS_RECEIVED, user_stats_received(app, if ok { RESULT_OK } else { RESULT_FAIL }, me));
            true
        }
        other => {
            crate::logfile::debug_ipc(format_args!(
                "Hello failed: mode={mode} app_id={} attempt={}/{} latency_ms={hello_ms} received_reply={}",
                env_app_id(),
                g.hello_attempts,
                MAX_HELLO_ATTEMPTS,
                other.is_some()
            ));
            false
        }
    }
}

pub fn user_stats_received(app: u32, result: i32, user: u64) -> Vec<u8> {
    let mut b = Bytes::new(24);
    b.u64(0, app as u64).i32(8, result).u64(16, user);
    b.0
}

/// Little-endian struct builder with explicit offsets (callback structs use
/// Steam's 8-byte packing, so offsets are written out by hand).
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn new(size: usize) -> Self {
        Self(vec![0; size])
    }
    fn put(&mut self, at: usize, b: &[u8]) -> &mut Self {
        if let Some(dst) = self.0.get_mut(at..at + b.len()) {
            dst.copy_from_slice(b);
        }
        self
    }
    pub fn u64(&mut self, at: usize, v: u64) -> &mut Self {
        self.put(at, &v.to_le_bytes())
    }
    pub fn i32(&mut self, at: usize, v: i32) -> &mut Self {
        self.put(at, &v.to_le_bytes())
    }
    pub fn u32(&mut self, at: usize, v: u32) -> &mut Self {
        self.put(at, &v.to_le_bytes())
    }
    pub fn u8(&mut self, at: usize, v: u8) -> &mut Self {
        self.put(at, &[v])
    }
    pub fn str(&mut self, at: usize, max: usize, s: &str) -> &mut Self {
        let n = s.len().min(max.saturating_sub(1));
        self.put(at, &s.as_bytes()[..n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn achievement_bits_follow_blocks() {
        let mut s = StatsState::default();
        s.load(&Stats {
            crc: 7,
            stats: vec![Stat { id: 1, name: "NumGames".into(), kind: 1, value: 3, ..Default::default() }],
            achievements: vec![
                Achievement { name: "ACH_WIN_ONE_GAME".into(), block: 21, bit: 0, ..Default::default() },
                Achievement { name: "ACH_TRAVEL_FAR".into(), block: 21, bit: 2, unlocked: true, unlock_time: 5, ..Default::default() },
            ],
        });
        assert_eq!(s.stats.len(), 2, "block stat added");
        let i = s.ach("ach_win_one_game").unwrap();
        s.set_ach(i, true);
        let block = s.stats.iter().find(|x| x.def.id == 21).unwrap();
        assert_eq!(block.value, 0b101, "bit 2 from the loaded unlock, bit 0 just set");
        assert_eq!(block.stored, 0b100);
        assert!(s.stat("NumGames").is_some());
        assert!(s.stat("").is_none(), "block stats aren't visible by name");
    }

    #[test]
    fn stats_snapshot_deduplicates_unlock_keys_and_gates_refresh() {
        let mut s = StatsState::default();
        let defs = [("First", 4, 1), ("FIRST", 5, 2), ("Alias", 4, 1), ("Bad", 4, 32), ("", 4, 2), ("Next", 4, 3)];
        s.load(&Stats {
            achievements: defs.into_iter().map(|(name, block, bit)| Achievement { name: name.into(), block, bit, ..Default::default() }).collect(),
            ..Default::default()
        });
        assert_eq!(s.achs.len(), 2);
        assert!(s.clean_for_refresh());
        let i = s.ach("first").unwrap();
        s.set_ach(i, true);
        s.set_ach(i, true);
        assert!(!s.clean_for_refresh());
        assert_eq!(s.stats[0].value, 2);
        s.set_ach(i, false);
        assert!(s.clean_for_refresh());
        s.storing = true;
        assert!(!s.clean_for_refresh());
    }

    #[test]
    fn api_call_result_signature_and_callback_message_layout() {
        use crate::CallbackMsg;
        use std::mem::{align_of, offset_of, size_of};

        // On x86 the call handle still occupies two stack slots. Check the
        // actual export's type without invoking it or selecting a client.
        let _: unsafe extern "C" fn(i32, u64, *mut u8, i32, i32, *mut bool) -> bool =
            crate::Steam_GetAPICallResult;
        let (size, align, size_offset) = match usize::BITS {
            32 => (16, 4, 12),
            64 => (24, 8, 16),
            bits => panic!("unexpected pointer width {bits}"),
        };
        assert_eq!(size_of::<CallbackMsg>(), size);
        assert_eq!(align_of::<CallbackMsg>(), align);
        assert_eq!(offset_of!(CallbackMsg, user), 0);
        assert_eq!(offset_of!(CallbackMsg, callback), 4);
        assert_eq!(offset_of!(CallbackMsg, param), 8);
        assert_eq!(offset_of!(CallbackMsg, size), size_offset);
    }

    #[test]
    fn api_call_completion_keeps_high_bits_and_completion_order() {
        // Private state only. Never drain a process-wide queue or run callbacks.
        let mut g = Global {
            session: None,
            hello_attempts: 0,
            started: Instant::now(),
            queue: VecDeque::new(),
            current: None,
            calls: HashMap::new(),
            next_call: 1,
            stats: StatsState::default(),
            other_stats: HashMap::new(),
            rich: Vec::new(),
            strings: HashSet::new(),
            streams: HashMap::new(),
            next_handle: 1,
            read_results: HashMap::new(),
            files: Vec::new(),
            tickets: HashMap::new(),
            encrypted_ticket: None,
            gamepad_text: GamepadTextInputState::default(),
        };
        let low = g.new_call();
        assert_eq!(low, 1);
        assert!(g.queue.is_empty());
        // Both IDs have identical low halves. Finish the second request first.
        g.next_call = 0x1234_5678_0000_0001;
        let payload = user_stats_received(42, RESULT_OK, 7);
        let high = g.call_now(cb::USER_STATS_RECEIVED, payload.clone());
        assert_eq!(high, 0x1234_5678_0000_0001);
        g.complete(low, cb::USER_STATS_RECEIVED, Vec::new(), true);

        // SteamAPICallCompleted_t is always 16 bytes, independent of the
        // pointer-sized CallbackMsg envelope. Check literal LE wire bytes.
        let (kind, first) = g.queue.pop_front().unwrap();
        assert_eq!(kind, 703);
        assert_eq!(first, [1, 0, 0, 0, 0x78, 0x56, 0x34, 0x12, 0x4d, 4, 0, 0, 24, 0, 0, 0]);
        let (kind, second) = g.queue.pop_front().unwrap();
        assert_eq!(kind, 703);
        assert_eq!(second, [1, 0, 0, 0, 0, 0, 0, 0, 0x4d, 4, 0, 0, 0, 0, 0, 0]);
        assert!(g.queue.is_empty());
        assert_eq!(g.calls.len(), 2);
        assert_eq!(g.calls[&high].callback, 1101);
        assert_eq!(g.calls[&high].data, payload);
        assert!(!g.calls[&high].failed);
        assert_eq!(g.calls[&low].callback, 1101);
        assert!(g.calls[&low].data.is_empty());
        assert!(g.calls[&low].failed);
    }

    #[test]
    fn callback_bytes() {
        let v = user_stats_received(480, 1, 76561197960287930);
        assert_eq!(v.len(), 24);
        assert_eq!(u64::from_le_bytes(v[16..24].try_into().unwrap()), 76561197960287930);
    }

    #[test]
    fn resolve_app_id_checks_env_fallbacks_and_steam_appid_txt() {
        let none = |_: &str| None;
        assert_eq!(resolve_app_id_with(none, &[]), 0);
        // SteamAppId takes priority when valid and non-zero.
        assert_eq!(
            resolve_app_id_with(
                |k| match k {
                    "SteamAppId" => Some("553420".into()),
                    "SteamGameId" => Some("480".into()),
                    _ => None,
                },
                &[]
            ),
            553420
        );
        // Zero / malformed SteamAppId falls through to SteamGameId / STEAM_COMPAT_APP_ID.
        assert_eq!(
            resolve_app_id_with(
                |k| match k {
                    "SteamAppId" => Some("0".into()),
                    "SteamGameId" => Some("not-a-number".into()),
                    "STEAM_COMPAT_APP_ID" => Some(" 553420 \n".into()),
                    _ => None,
                },
                &[]
            ),
            553420
        );
        // Falls back to steam_appid.txt when env vars are absent.
        let dir = std::env::temp_dir().join(format!("aurora-sc-appid-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("steam_appid.txt");
        std::fs::write(&file, "553420\r\n").unwrap();
        assert_eq!(resolve_app_id_with(none, std::slice::from_ref(&file)), 553420);
        std::fs::write(&file, "0\n").unwrap();
        assert_eq!(resolve_app_id_with(none, std::slice::from_ref(&file)), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn submitted_text_clears_only_after_free_last_callback() {
        let mut g = Global {
            session: None,
            hello_attempts: 0,
            started: Instant::now(),
            queue: VecDeque::new(),
            current: None,
            calls: HashMap::new(),
            next_call: 1,
            stats: StatsState::default(),
            other_stats: HashMap::new(),
            rich: Vec::new(),
            strings: HashSet::new(),
            streams: HashMap::new(),
            next_handle: 1,
            read_results: HashMap::new(),
            files: Vec::new(),
            tickets: HashMap::new(),
            encrypted_ticket: None,
            gamepad_text: GamepadTextInputState::default(),
        };
        let req_id = g.gamepad_text.alloc_request_id();
        g.gamepad_text.begin_modal(req_id, 0, 0, "Name".into(), 16, "old".into());
        let (ok, len) = g.gamepad_text.complete_modal(true, Some("Aurora"));
        assert!(ok && len == 7);
        g.post(cb::GAMEPAD_TEXT_INPUT_DISMISSED, gamepad_text_input_dismissed(ok, len, 553420));

        // While queued (before Steam_BGetCallback pops it), submitted text stays available.
        g.clear_submitted_text_after_callback();
        assert_eq!(g.gamepad_text.entered_text(), Some("Aurora"));

        // While active in `current` (during callback dispatch), submitted text stays available.
        let (_, payload) = g.queue.pop_front().unwrap();
        g.current = Some(payload);
        g.clear_submitted_text_after_callback();
        assert_eq!(g.gamepad_text.entered_text(), Some("Aurora"));

        // After Steam_FreeLastCallback sets `current = None`, submitted text is cleared cleanly.
        g.current = None;
        g.clear_submitted_text_after_callback();
        assert_eq!(g.gamepad_text.entered_text(), None);
        assert_eq!(g.gamepad_text.entered_text_len(), 0);
    }

    #[test]
    fn game_overlay_activated_callback_layout() {
        let buf = game_overlay_activated(true, true, 553420);
        assert_eq!(buf.len(), 12);
        assert_eq!(buf[0], 1);
        assert_eq!(buf[1], 1);
        assert_eq!(u32::from_le_bytes(buf[4..8].try_into().unwrap()), 553420);
        assert_eq!(u32::from_le_bytes(buf[8..12].try_into().unwrap()), 0);
    }
}

/// A folder Aurora named, as this process sees it. Under Proton the
/// app sends Linux paths: Wine converts them (to the library's drive letter,
/// e.g. E:\SteamLibrary\…, with names Windows can't use mangled); failing
/// that, drive Z: is the Linux root.
fn host_path(p: &str) -> String {
    if !(cfg!(windows) && p.starts_with('/')) {
        return p.to_string();
    }
    let dos = crate::win::wine_dos_path(p).unwrap_or_else(|| format!("Z:{}", p.replace('/', "\\")));
    crate::log!("path {p} -> {dos}");
    dos
}
