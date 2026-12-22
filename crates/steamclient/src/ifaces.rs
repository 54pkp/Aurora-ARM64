//! What the game gets when it calls a Steam interface method.
//!
//! Each function matches the C++ method it stands in for: `this` first, then
//! the method's arguments; methods returning a class take a hidden return
//! pointer right after `this`. Data comes from the session Aurora sent
//! at start-up; slow things (storing stats, other players' stats) run on a
//! thread and finish as Steam API call results.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::protocol::{Reply, Request, Session};
use crate::state::{self, Bytes, Global, cb, lock};
use crate::vt::Fp;
use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;

pub(crate) type This = *mut c_void;

/// Our implementation of `kind::name`, if we have one.
pub fn imp(kind: &str, name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    if let Some(f) = crate::extras::imp(kind, name)
        .or_else(|| crate::sns::imp(kind, name))
        .or_else(|| crate::gameserver::imp(kind, name))
    {
        return Some(f);
    }
    match (kind, name) {
        // ISteamClient
        ("ISteamClient", "CreateSteamPipe") => f!(c_create_pipe),
        ("ISteamClient", "BReleaseSteamPipe") => f!(c_release_pipe),
        ("ISteamClient", "ConnectToGlobalUser") => f!(c_connect_global),
        ("ISteamClient", "CreateLocalUser") => f!(c_create_local),
        ("ISteamClient", "ReleaseUser") => f!(c_release_user),
        ("ISteamClient", "GetISteamUtils") => f!(c_get_utils),
        ("ISteamClient", "BShutdownIfAllPipesClosed") => f!(c_shutdown_if_closed),
        ("ISteamClient", m) if m.starts_with("GetISteam") => f!(c_get),

        // ISteamUser
        ("ISteamUser", "GetHSteamUser") => f!(one),
        ("ISteamUser", "BLoggedOn") => f!(logged_on),
        ("ISteamUser", "GetSteamID") => f!(u_steam_id),
        ("ISteamUser", "GetUserDataFolder") => f!(u_userdata_folder),
        ("ISteamUser", "GetPlayerSteamLevel") => f!(u_level),
        ("ISteamUser", "UserHasLicenseForApp") => f!(u_has_license),
        ("ISteamUser", "BIsPhoneVerified" | "BIsTwoFactorEnabled") => f!(yes),
        ("ISteamUser", "GetAuthSessionTicket") => f!(u_auth_ticket),
        ("ISteamUser", "GetAuthTicketForWebApi") => f!(u_web_api_ticket),
        ("ISteamUser", "CancelAuthTicket") => f!(u_cancel_ticket),
        ("ISteamUser", "BeginAuthSession") => f!(u_begin_auth),
        ("ISteamUser", "EndAuthSession") => f!(u_end_auth),
        ("ISteamUser", "RequestEncryptedAppTicket") => f!(u_request_encrypted_ticket),
        ("ISteamUser", "GetEncryptedAppTicket") => f!(u_encrypted_ticket),

        // ISteamUtils
        ("ISteamUtils", "GetSecondsSinceAppActive" | "GetSecondsSinceComputerActive") => f!(ut_seconds),
        ("ISteamUtils", "GetConnectedUniverse") => f!(one),
        ("ISteamUtils", "GetServerRealTime") => f!(ut_real_time),
        ("ISteamUtils", "GetIPCountry") => f!(ut_country),
        ("ISteamUtils", "GetCurrentBatteryPower") => f!(ut_battery),
        ("ISteamUtils", "GetAppID") => f!(ut_app_id),
        ("ISteamUtils", "IsAPICallCompleted") => f!(ut_call_completed),
        ("ISteamUtils", "GetAPICallFailureReason") => f!(ut_call_failure),
        ("ISteamUtils", "GetAPICallResult") => f!(ut_call_result),
        ("ISteamUtils", "GetSteamUILanguage") => f!(ut_ui_language),
        ("ISteamUtils", "IsOverlayEnabled") => f!(ut_is_overlay_enabled),
        ("ISteamUtils", "IsSteamInBigPictureMode") => f!(ut_is_in_big_picture),
        ("ISteamUtils", "IsSteamRunningOnSteamDeck") => f!(ut_is_on_steam_deck),
        ("ISteamUtils", "ShowGamepadTextInput") => f!(ut_show_gamepad_text_input),
        ("ISteamUtils", "GetEnteredGamepadTextLength") => f!(ut_get_entered_gamepad_text_length),
        ("ISteamUtils", "GetEnteredGamepadTextInput") => f!(ut_get_entered_gamepad_text_input),
        ("ISteamUtils", "ShowFloatingGamepadTextInput") => f!(ut_show_floating_gamepad_text_input),
        ("ISteamUtils", "DismissFloatingGamepadTextInput") => f!(ut_dismiss_floating_gamepad_text_input),
        ("ISteamUtils", "DismissGamepadTextInput") => f!(ut_dismiss_gamepad_text_input),
        ("ISteamUtils", "InitFilterText") => f!(yes),
        ("ISteamUtils", "FilterText") => f!(ut_filter_text),

        // ISteamApps
        ("ISteamApps", "BIsSubscribed") => f!(has_session),
        ("ISteamApps", "GetCurrentGameLanguage") => f!(a_game_language),
        ("ISteamApps", "GetAvailableGameLanguages") => f!(a_available_languages),
        ("ISteamApps", "BIsSubscribedApp") => f!(a_owns),
        ("ISteamApps", "BIsDlcInstalled") => f!(a_has_dlc),
        ("ISteamApps", "GetDLCCount") => f!(a_dlc_count),
        ("ISteamApps", "BGetDLCDataByIndex") => f!(a_dlc_data),
        ("ISteamApps", "GetCurrentBetaName") => f!(a_beta_name),
        ("ISteamApps", "GetAppInstallDir") => f!(a_install_dir),
        ("ISteamApps", "BIsAppInstalled") => f!(a_installed),
        ("ISteamApps", "GetAppOwner") => f!(u_steam_id),
        ("ISteamApps", "GetLaunchQueryParam") => f!(empty_str),
        ("ISteamApps", "GetAppBuildId") => f!(a_build_id),
        ("ISteamApps", "SetDlcContext") => f!(yes),

        // ISteamFriends
        ("ISteamFriends", "GetPersonaName") => f!(fr_persona_name),
        ("ISteamFriends", "GetPersonaState") => f!(fr_my_state),
        ("ISteamFriends", "GetFriendCount") => f!(fr_count),
        ("ISteamFriends", "GetFriendByIndex") => f!(fr_by_index),
        ("ISteamFriends", "GetFriendRelationship") => f!(fr_relationship),
        ("ISteamFriends", "GetFriendPersonaState") => f!(fr_state),
        ("ISteamFriends", "GetFriendPersonaName") => f!(fr_name),
        ("ISteamFriends", "GetFriendGamePlayed") => f!(fr_game_played),
        ("ISteamFriends", "GetFriendPersonaNameHistory" | "GetClanName" | "GetClanTag" | "GetFriendsGroupName") => f!(empty_str),
        ("ISteamFriends", "GetFriendSteamLevel") => f!(fr_level),
        ("ISteamFriends", "HasFriend") => f!(fr_has_friend),
        ("ISteamFriends", "ActivateGameOverlayToWebPage") => f!(fr_overlay_web),
        ("ISteamFriends", "ActivateGameOverlay") => f!(fr_overlay),
        ("ISteamFriends", "ActivateGameOverlayToUser") => f!(fr_overlay_user),
        ("ISteamFriends", "ActivateGameOverlayInviteDialog") => f!(fr_overlay_invite),
        ("ISteamFriends", "ActivateGameOverlayInviteDialogConnectString") => f!(fr_overlay_invite_connect),
        ("ISteamFriends", "InviteUserToGame") => f!(fr_invite_to_game),
        ("ISteamFriends", "ActivateGameOverlayToStore") => f!(fr_overlay_store),
        ("ISteamFriends", "SetPlayedWith") => f!(fr_set_played_with),
        ("ISteamFriends", "SetRichPresence") => f!(fr_set_rich_presence),
        ("ISteamFriends", "ClearRichPresence") => f!(fr_clear_rich_presence),
        ("ISteamFriends", "GetFriendRichPresence") => f!(fr_rich_presence),
        ("ISteamFriends", "GetFriendRichPresenceKeyCount") => f!(fr_rich_presence_count),
        ("ISteamFriends", "GetFriendRichPresenceKeyByIndex") => f!(fr_rich_presence_key),

        // ISteamUserStats
        ("ISteamUserStats", "RequestCurrentStats") => f!(st_request_current),
        ("ISteamUserStats", "GetStatInt32") => f!(st_get_int),
        ("ISteamUserStats", "GetStatFloat") => f!(st_get_float),
        ("ISteamUserStats", "SetStatInt32") => f!(st_set_int),
        ("ISteamUserStats", "SetStatFloat") => f!(st_set_float),
        ("ISteamUserStats", "UpdateAvgRateStat") => f!(st_update_avg),
        ("ISteamUserStats", "GetAchievement") => f!(st_get_ach),
        ("ISteamUserStats", "SetAchievement") => f!(st_set_ach),
        ("ISteamUserStats", "ClearAchievement") => f!(st_clear_ach),
        ("ISteamUserStats", "GetAchievementAndUnlockTime") => f!(st_get_ach_time),
        ("ISteamUserStats", "StoreStats") => f!(st_store),
        ("ISteamUserStats", "GetAchievementDisplayAttribute") => f!(st_ach_attr),
        ("ISteamUserStats", "IndicateAchievementProgress") => f!(st_indicate_progress),
        ("ISteamUserStats", "GetNumAchievements") => f!(st_num_achs),
        ("ISteamUserStats", "GetAchievementName") => f!(st_ach_name),
        ("ISteamUserStats", "RequestUserStats") => f!(st_request_user),
        ("ISteamUserStats", "GetUserStatInt32") => f!(st_user_int),
        ("ISteamUserStats", "GetUserStatFloat") => f!(st_user_float),
        ("ISteamUserStats", "GetUserAchievement") => f!(st_user_ach),
        ("ISteamUserStats", "GetUserAchievementAndUnlockTime") => f!(st_user_ach_time),
        ("ISteamUserStats", "ResetAllStats") => f!(st_reset),
        ("ISteamUserStats", "AttachLeaderboardUGC") => f!(st_attach_ugc),
        ("ISteamUserStats", "GetNumberOfCurrentPlayers") => f!(st_current_players),
        ("ISteamUserStats", "RequestGlobalStats") => f!(st_global_stats),

        // ISteamRemoteStorage (the Steam Cloud file API)
        ("ISteamRemoteStorage", "FileWrite") => f!(rs_write),
        ("ISteamRemoteStorage", "FileRead") => f!(rs_read),
        ("ISteamRemoteStorage", "FileWriteAsync") => f!(rs_write_async),
        ("ISteamRemoteStorage", "FileReadAsync") => f!(rs_read_async),
        ("ISteamRemoteStorage", "FileReadAsyncComplete") => f!(rs_read_async_complete),
        ("ISteamRemoteStorage", "FileForget" | "SetSyncPlatforms" | "IsCloudEnabledForAccount" | "IsCloudEnabledForApp") => f!(yes),
        ("ISteamRemoteStorage", "BeginFileWriteBatch" | "EndFileWriteBatch") => f!(yes),
        ("ISteamRemoteStorage", "FileDelete") => f!(rs_delete),
        ("ISteamRemoteStorage", "FileShare") => f!(rs_share),
        ("ISteamRemoteStorage", "FileWriteStreamOpen") => f!(rs_stream_open),
        ("ISteamRemoteStorage", "FileWriteStreamWriteChunk") => f!(rs_stream_write),
        ("ISteamRemoteStorage", "FileWriteStreamClose") => f!(rs_stream_close),
        ("ISteamRemoteStorage", "FileWriteStreamCancel") => f!(rs_stream_cancel),
        ("ISteamRemoteStorage", "FileExists" | "FilePersisted") => f!(rs_exists),
        ("ISteamRemoteStorage", "GetFileSize") => f!(rs_size),
        ("ISteamRemoteStorage", "GetFileTimestamp") => f!(rs_timestamp),
        ("ISteamRemoteStorage", "GetSyncPlatforms") => f!(all_platforms),
        ("ISteamRemoteStorage", "GetFileCount") => f!(rs_count),
        ("ISteamRemoteStorage", "GetFileNameAndSize") => f!(rs_name_and_size),
        ("ISteamRemoteStorage", "GetQuota") => f!(rs_quota),
        ("ISteamRemoteStorage", "GetQuota32") => f!(rs_quota32),

        // ISteamHTMLSurface (complete CreateBrowser and spawn on-demand
        // aurora-html-helper on LoadURL for interactive sign-in flows)
        ("ISteamHTMLSurface", "Init") => f!(yes),
        ("ISteamHTMLSurface", "Shutdown") => f!(html_shutdown),
        ("ISteamHTMLSurface", "CreateBrowser") => f!(html_create_browser),
        ("ISteamHTMLSurface", "RemoveBrowser") => f!(html_remove_browser),
        ("ISteamHTMLSurface", "LoadURL") => f!(html_load_url),
        ("ISteamHTMLSurface", "SetSize") => f!(html_set_size),
        ("ISteamRemoteStorage", "GetLocalFileChange") => f!(empty_str),

        // ISteamMatchmaking: Steam lobbies (lobby.rs); P2P packets (p2p.rs).
        ("ISteamMatchmaking", m) => crate::lobby::imp(m),
        ("ISteamNetworking", m) => crate::p2p::imp(m),

        // ISteamNetworkingUtils
        ("ISteamNetworkingUtils", "GetLocalTimestamp") => f!(nu_timestamp),
        ("ISteamNetworkingUtils", "GetConfigValue") => f!(minus_one),
        _ => None,
    }
}

// ---------------------------------------------------------------- helpers

pub(crate) unsafe fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

/// Largest byte offset `<= max_bytes.min(s.len())` that lies on a UTF-8 char boundary.
pub(crate) fn utf8_floor_boundary(s: &str, max_bytes: usize) -> usize {
    let mut n = s.len().min(max_bytes);
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}

/// Copy `s` plus a NUL into `buf` (`len` bytes), truncating cleanly on a UTF-8
/// character boundary so multi-byte sequences are never split. Returns bytes written.
pub(crate) fn copy_out(s: &str, buf: *mut c_char, len: usize) -> usize {
    if buf.is_null() || len == 0 {
        return 0;
    }
    let n = utf8_floor_boundary(s, len - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(s.as_ptr(), buf.cast::<u8>(), n);
        *buf.add(n) = 0;
    }
    n + 1
}

pub(crate) fn put<T>(p: *mut T, v: T) {
    if !p.is_null() {
        unsafe { p.write_unaligned(v) };
    }
}

fn with_session<R>(f: impl FnOnce(&Session) -> R) -> Option<R> {
    lock().session.as_ref().map(f)
}

extern "C" fn one() -> i32 {
    1
}
extern "C" fn yes() -> bool {
    true
}
extern "C" fn minus_one() -> i32 {
    -1
}
extern "C" fn all_platforms() -> u32 {
    u32::MAX
}
extern "C" fn empty_str() -> *const c_char {
    c"".as_ptr()
}
/// Signed in and connected; false in offline mode, like Steam.
extern "C" fn logged_on(_t: This) -> bool {
    lock().session.as_ref().is_some_and(|s| !s.offline)
}
/// A Aurora session exists (online or offline).
extern "C" fn has_session(_t: This) -> bool {
    lock().session.is_some()
}

// ----------------------------------------------------------- ISteamClient

extern "C" fn c_create_pipe(_t: This) -> i32 {
    1
}
extern "C" fn c_release_pipe(_t: This, _pipe: i32) -> bool {
    true
}
extern "C" fn c_connect_global(_t: This, _pipe: i32) -> i32 {
    if state::ensure_session() { 1 } else { 0 }
}
/// Used by game servers (SteamGameServer_Init); they get a user that can't
/// do much, like an anonymous server.
extern "C" fn c_create_local(_t: This, pipe: *mut i32, _account_type: i32) -> i32 {
    put(pipe, 1);
    1
}
extern "C" fn c_release_user(_t: This, _pipe: i32, _user: i32) {}
extern "C" fn c_shutdown_if_closed(_t: This) -> bool {
    false
}
/// Every `GetISteamXxx(user, pipe, version)`: the version picks the object.
extern "C" fn c_get(_t: This, _user: i32, _pipe: i32, version: *const c_char) -> *mut c_void {
    interface(version)
}
extern "C" fn c_get_utils(_t: This, _pipe: i32, version: *const c_char) -> *mut c_void {
    interface(version)
}

pub fn interface(version: *const c_char) -> *mut c_void {
    let v = unsafe { text(version) };
    if v.is_empty() { std::ptr::null_mut() } else { crate::vt::get(&v) }
}

// ------------------------------------------------------------- ISteamUser

#[cfg(windows)]
extern "C" fn u_steam_id(_t: This, ret: *mut u64) -> *mut u64 {
    put(ret, lock().me());
    ret
}

#[cfg(unix)]
extern "C" fn u_steam_id(_t: This) -> crate::vt::CSteamID {
    crate::vt::CSteamID(lock().me())
}
/// Translate a Linux POSIX `/...` path to a Wine `Z:\...` path and normalize
/// `/` separators on Windows drive-letter paths.
fn translate_wine_path(p: &str) -> String {
    if p.starts_with('/') {
        let trimmed = p.trim_start_matches('/');
        if trimmed.is_empty() {
            return "Z:\\".to_string();
        }
        return format!("Z:\\{}", trimmed.replace('/', "\\"));
    }
    let bytes = p.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return p.replace('/', "\\");
    }
    p.to_string()
}

/// Convert a host path to the path representation expected by the guest OS.
/// Inside the Windows/Wine guest DLL, raw POSIX `/...` paths are mapped through
/// Wine's DOS path resolver (falling back to `Z:\...`) so `GetAppInstallDir`,
/// `GetUserDataFolder`, and `ISteamRemoteStorage` file I/O work under Proton.
fn guest_path(p: &str) -> String {
    if !cfg!(windows) {
        return p.to_string();
    }
    if p.starts_with('/') {
        if let Some(dos) = crate::win::wine_dos_path(p) {
            return translate_wine_path(&dos);
        }
    }
    translate_wine_path(p)
}

extern "C" fn u_userdata_folder(_t: This, buf: *mut c_char, len: i32) -> bool {
    let Some(dir) = user_dir().map(|d| d.join("local")) else { return false };
    let _ = std::fs::create_dir_all(&dir);
    let s = guest_path(&dir.to_string_lossy());
    if s.len() + 1 > len.max(0) as usize {
        return false;
    }
    copy_out(&s, buf, len as usize);
    true
}
extern "C" fn u_level(_t: This) -> i32 {
    with_session(|s| s.level as i32).unwrap_or(0)
}
/// EUserHasLicenseForAppResult: 0 has it, 1 doesn't, 2 can't tell.
pub(crate) extern "C" fn u_has_license(_t: This, user: u64, app: u32) -> i32 {
    with_session(|s| if user != s.steam_id { 2 } else if s.app_id == app || s.owned.contains(&app) { 0 } else { 1 }).unwrap_or(2)
}
/// GetAuthSessionTicket(buffer, size, *written[, identity]): a ticket the
/// game hands its server (or EOS), which checks it with Steam. Steam must
/// accept the ticket list first; GetAuthSessionTicketResponse_t says when.
pub(crate) extern "C" fn u_auth_ticket(_t: This, buf: *mut u8, max: i32, len: *mut u32) -> u32 {
    put(len, 0);
    let Some(Reply::Ticket { ticket, crc, seq }) = crate::ipc::request(Request::AuthTicket { identity: String::new() }) else {
        crate::log!("no auth ticket");
        return 0;
    };
    if buf.is_null() || ticket.len() > max.max(0) as usize {
        return 0;
    }
    unsafe { std::ptr::copy_nonoverlapping(ticket.as_ptr(), buf, ticket.len()) };
    put(len, ticket.len() as u32);
    let handle = new_ticket_handle(crc);
    std::thread::spawn(move || {
        let ok = matches!(crate::ipc::request(Request::AuthTicketWait { seq }), Some(Reply::Ok));
        let mut b = Bytes::new(8);
        b.u32(0, handle).i32(4, if ok { state::RESULT_OK } else { state::RESULT_FAIL });
        lock().post(cb::GET_AUTH_SESSION_TICKET_RESPONSE, b.0);
    });
    handle
}

fn new_ticket_handle(crc: u32) -> u32 {
    let mut g = lock();
    let h = g.next_handle as u32;
    g.next_handle += 1;
    g.tickets.insert(h, crc);
    h
}

/// GetAuthTicketForWebApi(identity): the ticket arrives in
/// GetTicketForWebApiResponse_t.
extern "C" fn u_web_api_ticket(_t: This, identity: *const c_char) -> u32 {
    let identity = unsafe { text(identity) };
    let handle = {
        let mut g = lock();
        let h = g.next_handle as u32;
        g.next_handle += 1;
        h
    };
    std::thread::spawn(move || {
        let mut b = Bytes::new(2572);
        b.u32(0, handle);
        match crate::ipc::request(Request::AuthTicket { identity }) {
            Some(Reply::Ticket { ticket, crc, seq }) if ticket.len() <= 2560 => {
                lock().tickets.insert(handle, crc);
                let ok = matches!(crate::ipc::request(Request::AuthTicketWait { seq }), Some(Reply::Ok));
                b.i32(4, if ok { state::RESULT_OK } else { state::RESULT_FAIL }).i32(8, ticket.len() as i32);
                b.0[12..12 + ticket.len()].copy_from_slice(&ticket);
            }
            _ => {
                b.i32(4, state::RESULT_NO_CONNECTION);
            }
        }
        lock().post(cb::GET_TICKET_FOR_WEB_API_RESPONSE, b.0);
    });
    handle
}
pub(crate) extern "C" fn u_cancel_ticket(_t: This, handle: u32) {
    if let Some(crc) = lock().tickets.remove(&handle) {
        std::thread::spawn(move || crate::ipc::request(Request::CancelTicket { crc }));
    }
}
/// BeginAuthSession(ticket, size, player): we're the host checking a
/// player's ticket; the verdict comes in ValidateAuthTicketResponse_t.
pub(crate) extern "C" fn u_begin_auth(_t: This, ticket: *const u8, len: i32, user: u64) -> i32 {
    if ticket.is_null() || len <= 0 || len > 8192 {
        return 1; // k_EBeginAuthSessionResultInvalidTicket
    }
    let ticket = slice(ticket, len as usize).to_vec();
    std::thread::spawn(move || {
        let (response, owner) = match crate::ipc::request(Request::BeginAuth { steam_id: user, ticket }) {
            Some(Reply::AuthResult { response, owner }) => (response, owner),
            _ => (1, 0), // k_EAuthSessionResponseUserNotConnectedToSteam
        };
        crate::log!("ticket of {user}: response {response}");
        let mut b = Bytes::new(24);
        b.u64(0, user).i32(8, response as i32).u64(16, if owner == 0 { user } else { owner });
        lock().post(cb::VALIDATE_AUTH_TICKET_RESPONSE, b.0);
    });
    0 // k_EBeginAuthSessionResultOK
}
pub(crate) extern "C" fn u_end_auth(_t: This, user: u64) {
    std::thread::spawn(move || crate::ipc::request(Request::EndAuth { steam_id: user }));
}
extern "C" fn u_request_encrypted_ticket(_t: This, data: *const c_void, len: i32) -> u64 {
    let data = slice(data.cast(), len.max(0) as usize).to_vec();
    let call = lock().new_call();
    std::thread::spawn(move || {
        let result = match crate::ipc::request(Request::EncryptedTicket { data }) {
            Some(Reply::Bytes { data }) => {
                lock().encrypted_ticket = Some(data);
                state::RESULT_OK
            }
            _ => state::RESULT_NO_CONNECTION,
        };
        let mut b = Bytes::new(4);
        b.i32(0, result);
        lock().complete(call, cb::ENCRYPTED_APP_TICKET_RESPONSE, b.0, false);
    });
    call
}
extern "C" fn u_encrypted_ticket(_t: This, buf: *mut u8, max: i32, len: *mut u32) -> bool {
    let Some(t) = lock().encrypted_ticket.clone() else {
        put(len, 0);
        return false;
    };
    put(len, t.len() as u32);
    if buf.is_null() || t.len() > max.max(0) as usize {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(t.as_ptr(), buf, t.len()) };
    true
}

extern "C" fn html_create_browser(_t: This, _ua: *const c_char, _css: *const c_char) -> u64 {
    static NEXT_HANDLE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let mut views = html_views();
    let handle = loop {
        let id = NEXT_HANDLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if id != 0 && !views.contains_key(&id) {
            break id;
        }
    };
    let mut g = lock();
    let call = g.new_call();
    views.insert(handle, HtmlView::new(call));
    g.complete(call, cb::HTML_BROWSER_READY, handle.to_le_bytes().to_vec(), false);
    call
}

use std::sync::{Arc, Mutex, Weak};

type HtmlPipe<W = std::process::ChildStdin> = Mutex<Option<W>>;
type HtmlInput = Arc<HtmlPipe>;
type HtmlViews = std::collections::HashMap<u32, HtmlView>;

struct HtmlView<W = std::process::ChildStdin> {
    call: u64,
    input: Option<Arc<HtmlPipe<W>>>,
    size: (u32, u32),
}

impl<W> HtmlView<W> {
    fn new(call: u64) -> Self {
        Self { call, input: None, size: (700, 720) }
    }

    fn owns(&self, source: &Weak<HtmlPipe<W>>) -> bool {
        self.input.as_ref().is_some_and(|input| source.ptr_eq(&Arc::downgrade(input)))
    }

    fn retire(&mut self, source: &Weak<HtmlPipe<W>>) -> bool {
        if !self.owns(source) {
            return false;
        }
        self.input = None;
        true
    }
}

// HTML registry before Global. Never hold either lock across pipe writes or wait().
fn html_views() -> std::sync::MutexGuard<'static, HtmlViews> {
    static VIEWS: std::sync::LazyLock<Mutex<HtmlViews>> = std::sync::LazyLock::new(Default::default);
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

fn find_html_helper() -> PathBuf {
    if let Some(p) = std::env::var_os("AURORA_HTML_HELPER").filter(|s| !s.is_empty()).map(PathBuf::from) {
        if p.is_file() {
            return p;
        }
    }
    let bin = if cfg!(windows) { "aurora-html-helper.exe" } else { "aurora-html-helper" };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(bin)
}

// Copy only initialized scalar fields into a zeroed ABI-sized payload.
// The native structs have padding, including between the redirect flag
// and the title pointer. Copying the entire struct would expose those bytes.
macro_rules! html_payload {
    ($ty:ident { $($field:ident: $value:expr),+ $(,)? }) => {{
        let mut payload = vec![0u8; std::mem::size_of::<$ty>()];
        $(
            let at = std::mem::offset_of!($ty, $field);
            let bytes = ($value).to_ne_bytes();
            payload[at..at + bytes.len()].copy_from_slice(&bytes);
        )+
        payload
    }};
}

#[cfg_attr(windows, repr(C))]
#[cfg_attr(not(windows), repr(C, packed(4)))]
#[derive(Clone, Copy)]
struct HtmlStartRequestCb {
    handle: u32,
    url: *const c_char,
    target: *const c_char,
    post: *const c_char,
    is_redirect: u8,
}

#[cfg_attr(windows, repr(C))]
#[cfg_attr(not(windows), repr(C, packed(4)))]
#[derive(Clone, Copy)]
struct HtmlUrlChangedCb {
    handle: u32,
    url: *const c_char,
    post: *const c_char,
    is_redirect: u8,
    title: *const c_char,
    new_navigation: u8,
}

#[cfg_attr(windows, repr(C))]
#[cfg_attr(not(windows), repr(C, packed(4)))]
#[derive(Clone, Copy)]
struct HtmlFinishedRequestCb {
    handle: u32,
    url: *const c_char,
    title: *const c_char,
}

fn spawn_html_helper(
    handle: u32,
    initial_size: (u32, u32),
    source: Weak<HtmlPipe>,
) -> Option<std::process::ChildStdin> {
    use std::io::BufReader;
    use std::process::{Command, Stdio};

    let bin = find_html_helper();
    let mut cmd = Command::new(&bin);
    cmd.arg("--title")
        .arg("Sign In")
        .arg("--width")
        .arg(initial_size.0.clamp(320, 3840).to_string())
        .arg("--height")
        .arg(initial_size.1.clamp(240, 2160).to_string())
        .env_remove("LD_PRELOAD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Start the worker first. Failure to create it must not leave a child
    // without a reader, or unwind through the C interface.
    let (started, ready) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new().name("html-reader".into()).spawn(move || {
        let Ok(mut child) = cmd.spawn() else { return };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            drop(started);
            let _ = child.wait();
            return;
        };
        if started.send(stdin).is_ok() {
            drop(started);
            read_html_events(BufReader::new(stdout), |line| {
                let views = html_views();
                if !views.get(&handle).is_some_and(|view| view.owns(&source)) {
                    return false;
                }
                post_html_event(&mut lock(), handle, line);
                true
            });
            finish_html_helper(handle, &source);
        }
        let _ = child.wait();
    }).ok()?;
    ready.recv().ok()
}

fn read_html_events(mut reader: impl std::io::BufRead, mut post: impl FnMut(&str) -> bool) {
    let mut buf = String::new();
    loop {
        buf.clear();
        if reader.read_line(&mut buf).is_err() || !buf.ends_with('\n') {
            break;
        }
        let line = buf.trim_end_matches(['\r', '\n']);
        if line == "CLOSED" || !post(line) {
            break;
        }
    }
}

fn finish_html_helper(handle: u32, source: &Weak<HtmlPipe>) {
    let mut views = html_views();
    if views.get_mut(&handle).is_some_and(|view| view.retire(source)) {
        lock().post(cb::HTML_CLOSE_BROWSER, handle.to_le_bytes().to_vec());
    }
}

fn post_html_event(g: &mut Global, handle: u32, line: &str) {
    let Some((kind, body)) = line.split_once(' ') else { return };
    let (redirect, url) = match kind {
        "START" | "URL" => match body.split_once(' ') {
            Some(("0", url)) => (0u8, url),
            Some(("1", url)) => (1u8, url),
            _ => return,
        },
        "FINISHED" => (0, body),
        _ => return,
    };
    if url.is_empty() || url.contains('\0') {
        return;
    }
    let url = g.intern(url) as usize;
    let empty = g.intern("") as usize;
    let (kind, data) = match kind {
        "START" => (cb::HTML_START_REQUEST, html_payload!(HtmlStartRequestCb {
            handle: handle, url: url, target: empty, post: empty, is_redirect: redirect,
        })),
        "URL" => (cb::HTML_URL_CHANGED, html_payload!(HtmlUrlChangedCb {
            handle: handle, url: url, post: empty, is_redirect: redirect, title: empty, new_navigation: 1u8,
        })),
        _ => (cb::HTML_FINISHED_REQUEST, html_payload!(HtmlFinishedRequestCb {
            handle: handle, url: url, title: empty,
        })),
    };
    g.post(kind, data);
}

extern "C" fn html_load_url(_t: This, handle: u32, url: *const c_char, _post: *const c_char) {
    let url = unsafe { text(url) }.replace(['\r', '\n'], "");
    if url.trim().is_empty() {
        return;
    }
    let mut views = html_views();
    let Some(view) = views.get_mut(&handle) else { return };
    if view.input.is_none() {
        // Reopening a view explicitly supersedes its previous helper's queued
        // navigation and close. Keep any unconsumed BrowserReady receipt.
        lock().queue.retain(|(kind, data)| {
            *kind == cb::API_CALL_COMPLETED || !html_event_matches(*kind, data, Some((handle, view.call)))
        });
    }
    let input = view.input.get_or_insert_with(Arc::default).clone();
    drop(views);
    send_html_input(handle, input, None, format_args!("LOAD {url}"));
}

extern "C" fn html_set_size(_t: This, handle: u32, w: u32, h: u32) {
    if w == 0 || h == 0 {
        return;
    }
    let mut views = html_views();
    let Some(view) = views.get_mut(&handle) else { return };
    // Games can resize immediately after BrowserReady, before the first
    // navigation. The next helper must inherit this size without starting now.
    let (w, h) = (w.clamp(320, 3840), h.clamp(240, 2160));
    if view.size == (w, h) {
        return;
    }
    view.size = (w, h);
    let Some(input) = view.input.clone() else { return };
    drop(views);
    send_html_input(handle, input, Some((w, h)), format_args!("SIZE {w} {h}"));
}

fn send_html_input(handle: u32, input: HtmlInput, size: Option<(u32, u32)>, args: std::fmt::Arguments<'_>) {
    let source = Arc::downgrade(&input);
    let Ok(mut writer) = input.lock() else {
        return finish_html_helper(handle, &source);
    };
    let current_size = || {
        html_views().get(&handle)
            .filter(|view| view.owns(&source) && size.is_none_or(|size| view.size == size))
            .map(|view| view.size)
    };
    let Some(initial) = current_size() else { return };
    if writer.is_none() {
        // Register before spawning so RemoveBrowser and unrelated views can
        // proceed while this one waits for the command reader.
        *writer = spawn_html_helper(handle, initial, source.clone());
    }
    if let Some(stdin) = writer.as_mut() {
        if current_size().is_none() || write_html_command(stdin, args) {
            return;
        }
    }
    finish_html_helper(handle, &source);
}

fn write_html_command(writer: &mut impl std::io::Write, args: std::fmt::Arguments<'_>) -> bool {
    writeln!(writer, "{args}").and_then(|_| writer.flush()).is_ok()
}

// BrowserReady is wrapped in APICallCompleted (call at 0, callback at 8).
// Never touch Global::current, which may still be borrowed by the game.
fn html_ready_notice(bytes: &[u8], call: Option<u64>) -> bool {
    bytes.get(8..12) == Some(cb::HTML_BROWSER_READY.to_le_bytes().as_slice())
        && call.is_none_or(|id| bytes.starts_with(&id.to_le_bytes()))
}

fn html_event_matches(callback: i32, bytes: &[u8], target: Option<(u32, u64)>) -> bool {
    match callback {
        cb::HTML_START_REQUEST | cb::HTML_URL_CHANGED | cb::HTML_FINISHED_REQUEST | cb::HTML_CLOSE_BROWSER => {
            target.is_none_or(|(handle, _)| bytes.starts_with(&handle.to_le_bytes()))
        }
        cb::API_CALL_COMPLETED => html_ready_notice(bytes, target.map(|(_, call)| call)),
        _ => false,
    }
}

extern "C" fn html_remove_browser(_t: This, handle: u32) {
    let mut views = html_views();
    let Some(view) = views.remove(&handle) else { return };
    {
        let mut g = lock();
        g.calls.remove(&view.call);
        g.queue.retain(|(kind, data)| !html_event_matches(*kind, data, Some((handle, view.call))));
    }
    drop(views);
    close_html_input(view.input);
}

extern "C" fn html_shutdown(_t: This) -> bool {
    let removed = {
        let mut views = html_views();
        let mut g = lock();
        g.calls.retain(|_, call| call.callback != cb::HTML_BROWSER_READY);
        g.queue.retain(|(kind, data)| !html_event_matches(*kind, data, None));
        std::mem::take(&mut *views)
    };
    for view in removed.into_values() {
        close_html_input(view.input);
    }
    true
}

fn close_html_input<W: std::io::Write>(input: Option<Arc<HtmlPipe<W>>>) {
    // If a writer is busy, its final drop signals EOF to the helper.
    let Some(input) = input else { return };
    let Ok(mut writer) = input.try_lock() else { return };
    if let Some(stdin) = writer.as_mut() {
        write_html_command(stdin, format_args!("CLOSE"));
    }
}

#[cfg(test)]
mod html_tests {
    use super::*;

    #[test]
    fn html_size_before_first_load_is_saved_without_a_worker() {
        let this = std::ptr::null_mut();
        let call = html_create_browser(this, std::ptr::null(), std::ptr::null());
        let id = u32::from_le_bytes(lock().calls[&call].data.as_slice().try_into().unwrap());
        html_set_size(this, id, 1280, 800);
        html_set_size(this, id, 0, 240);
        assert_eq!(html_views()[&id].size, (1280, 800));
        html_set_size(this, id, 10, u32::MAX);
        assert_eq!(html_views()[&id].size, (320, 2160));
        assert!(html_views()[&id].input.is_none());
        html_remove_browser(this, id);
    }

    #[test]
    fn html_failed_start_posts_one_close_and_leaves_a_retry_possible() {
        let this = std::ptr::null_mut();
        let call = html_create_browser(this, std::ptr::null(), std::ptr::null());
        let id = u32::from_le_bytes(lock().calls[&call].data.as_slice().try_into().unwrap());
        let source = {
            let mut views = html_views();
            Arc::downgrade(views.get_mut(&id).unwrap().input.get_or_insert_with(Arc::default))
        };
        finish_html_helper(id, &source);
        finish_html_helper(id, &source);
        assert!(html_views()[&id].input.is_none());
        let count = lock().queue.iter().filter(|(kind, data)| {
            *kind == cb::HTML_CLOSE_BROWSER && data.as_slice() == id.to_le_bytes()
        }).count();
        assert_eq!(count, 1);
        html_remove_browser(this, id);
    }

    #[test]
    fn html_payload_native_layout_across_guest_widths() {
        use std::mem::{offset_of, size_of};
        let layout = (
            size_of::<HtmlStartRequestCb>(), size_of::<HtmlUrlChangedCb>(), size_of::<HtmlFinishedRequestCb>(),
            offset_of!(HtmlUrlChangedCb, url), offset_of!(HtmlUrlChangedCb, post),
            offset_of!(HtmlUrlChangedCb, is_redirect), offset_of!(HtmlUrlChangedCb, title),
            offset_of!(HtmlUrlChangedCb, new_navigation),
        );
        let expected = match (usize::BITS, cfg!(windows)) {
            (32, _) => (20, 24, 12, 4, 8, 12, 16, 20),
            (64, true) => (40, 48, 24, 8, 16, 24, 32, 40),
            (64, false) => (32, 36, 20, 4, 12, 20, 24, 32),
            _ => panic!("unsupported pointer size"),
        };
        assert_eq!(layout, expected);
    }

    #[test]
    fn html_old_reader_cannot_retire_a_replacement() {
        let mut view = HtmlView::<Vec<u8>>::new(7);
        view.input = Some(Arc::default());
        let old = Arc::downgrade(view.input.as_ref().unwrap());
        assert!(view.retire(&old));
        assert!(old.upgrade().is_none());
        view.input = Some(Arc::default());
        assert!(!view.retire(&old));
        assert!(view.input.is_some());
    }

    #[test]
    fn html_remove_matches_only_its_own_events_and_ready_call() {
        let target = Some((4, 99));
        let mut ready = Bytes::new(16);
        ready.u64(0, 99).i32(8, cb::HTML_BROWSER_READY).u32(12, 4);
        assert!(html_event_matches(cb::API_CALL_COMPLETED, &ready.0, target));
        assert!(!html_event_matches(cb::API_CALL_COMPLETED, &ready.0, Some((5, 100))));
        assert!(html_event_matches(cb::HTML_CLOSE_BROWSER, &4u32.to_le_bytes(), target));
        assert!(!html_event_matches(cb::HTML_URL_CHANGED, &5u32.to_le_bytes(), target));
        assert!(html_event_matches(cb::HTML_URL_CHANGED, &5u32.to_le_bytes(), None));
        ready.i32(8, 123);
        assert!(!html_event_matches(cb::API_CALL_COMPLETED, &ready.0, None));
        assert!(!html_event_matches(cb::API_CALL_COMPLETED, &[], None));
    }

    #[test]
    fn html_closed_eof_and_reader_revocation_stop_delivery() {
        for input in [
            &b"URL 0 a\nCLOSED\nFINISHED late\n"[..],
            &b"URL 0 a\nFINISHED fragment"[..],
            &b"URL 0 a\n\xff\n"[..],
        ] {
            let mut events = Vec::new();
            read_html_events(input, |line| {
                events.push(line.to_owned());
                true
            });
            assert_eq!(events, ["URL 0 a"]);
        }
        let mut calls = 0;
        read_html_events(&b"READY\nFINISHED late\n"[..], |_| {
            calls += 1;
            false
        });
        assert_eq!(calls, 1);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    fn html_linux_payload_preserves_offsets_and_zeroes_padding() {
        assert_eq!(std::mem::size_of::<HtmlStartRequestCb>(), 32);
        assert_eq!(std::mem::size_of::<HtmlFinishedRequestCb>(), 20);
        let data = html_payload!(HtmlUrlChangedCb {
            handle: 9u32, url: 1usize, post: 2usize, is_redirect: 1u8, title: 3usize, new_navigation: 1u8,
        });
        assert_eq!(data.len(), 36);
        assert_eq!(&data[0..4], &9u32.to_ne_bytes());
        assert_eq!(&data[4..12], &1usize.to_ne_bytes());
        assert_eq!(&data[12..20], &2usize.to_ne_bytes());
        assert_eq!(&data[20..24], &[1, 0, 0, 0]);
        assert_eq!(&data[24..32], &3usize.to_ne_bytes());
        assert_eq!(&data[32..], &[1, 0, 0, 0]);
    }

    #[test]
    fn html_poll_retries_short_buffer_and_removes_only_consumed_notice() {
        let null = std::ptr::null();
        let this = std::ptr::null_mut();
        let call = html_create_browser(this, null, null);
        let mut data = [0u8; 4];
        let mut failed = false;
        assert!(!call_result(call, data.as_mut_ptr(), 3, cb::HTML_BROWSER_READY, &mut failed));
        assert!(failed);
        assert_eq!(data, [0; 4]);
        assert!(!call_result(call, std::ptr::null_mut(), 4, cb::HTML_BROWSER_READY, &mut failed));
        assert!(call_result(call, data.as_mut_ptr(), 4, cb::HTML_BROWSER_READY, &mut failed));
        assert!(!failed);
        let handle = u32::from_le_bytes(data);
        assert_ne!(handle, 0);
        assert!(!lock().queue.iter().any(|(kind, bytes)| {
            *kind == cb::API_CALL_COMPLETED && html_ready_notice(bytes, Some(call))
        }));
        html_remove_browser(this, handle);
        assert!(!html_views().contains_key(&handle));
    }

    #[test]
    fn html_busy_pipe_cancel_and_failed_writer_need_no_child() {
        let input = Arc::new(Mutex::new(Some(Vec::new())));
        {
            let mut writer = input.lock().unwrap();
            let target = writer.as_mut().unwrap();
            assert!(write_html_command(target, format_args!("LOAD fixture")));
            close_html_input(Some(input.clone()));
            assert_eq!(target.as_slice(), b"LOAD fixture\n");
        }
        close_html_input(Some(input.clone()));
        assert_eq!(input.lock().unwrap().as_deref(), Some(&b"LOAD fixture\nCLOSE\n"[..]));
        let mut full = &mut [0u8; 0][..];
        assert!(!write_html_command(&mut full, format_args!("LOAD fixture")));
    }

    #[test]
    fn html_remove_before_poll_keeps_other_view_navigation() {
        let create = || {
            let call = html_create_browser(std::ptr::null_mut(), std::ptr::null(), std::ptr::null());
            let id = u32::from_le_bytes(lock().calls[&call].data.as_slice().try_into().unwrap());
            (id, call)
        };
        let first = create();
        let second = create();
        {
            let mut g = lock();
            post_html_event(&mut g, first.0, "START 0 fixture");
            post_html_event(&mut g, second.0, "URL 1 fixture");
            post_html_event(&mut g, second.0, "FINISHED fixture");
        }
        html_remove_browser(std::ptr::null_mut(), first.0);
        {
            let g = lock();
            assert!(!g.calls.contains_key(&first.1));
            assert!(g.calls.contains_key(&second.1));
            let events = |target| {
                g.queue.iter()
                    .filter(|(k, data)| html_event_matches(*k, data, Some(target)))
                    .map(|(k, _)| *k)
                    .collect::<Vec<_>>()
            };
            assert!(events(first).is_empty());
            assert_eq!(events(second), [cb::API_CALL_COMPLETED, cb::HTML_URL_CHANGED, cb::HTML_FINISHED_REQUEST]);
        }
        html_remove_browser(std::ptr::null_mut(), second.0);
    }
}

/// `<Steam>/userdata/<account id>/<app id>`.
fn user_dir() -> Option<PathBuf> {
    with_session(|s| {
        let root = PathBuf::from(guest_path(&s.steam_root));
        root.join("userdata").join((s.steam_id & 0xFFFF_FFFF).to_string()).join(s.app_id.to_string())
    })
    .filter(|_| lock().session.as_ref().is_some_and(|s| !s.steam_root.is_empty()))
}

// ------------------------------------------------------------ ISteamUtils

extern "C" fn ut_seconds(_t: This) -> u32 {
    lock().started.elapsed().as_secs() as u32
}
extern "C" fn ut_real_time(_t: This) -> u32 {
    state::now()
}
extern "C" fn ut_country(_t: This) -> *const c_char {
    let mut g = lock();
    let c = g.session.as_ref().map(|s| s.country.clone()).unwrap_or_default();
    g.intern(&c)
}
extern "C" fn ut_battery(_t: This) -> u8 {
    255
}
extern "C" fn ut_app_id(_t: This) -> u32 {
    lock().app_id()
}
extern "C" fn ut_call_completed(_t: This, call: u64, failed: *mut bool) -> bool {
    let g = lock();
    match g.calls.get(&call) {
        Some(c) => {
            put(failed, c.failed);
            true
        }
        None => false,
    }
}
/// ESteamAPICallFailure: -1 none, 2 invalid handle.
extern "C" fn ut_call_failure(_t: This, call: u64) -> i32 {
    if lock().calls.contains_key(&call) { -1 } else { 2 }
}
extern "C" fn ut_call_result(_t: This, call: u64, buf: *mut u8, size: i32, expected: i32, failed: *mut bool) -> bool {
    call_result(call, buf, size, expected, failed)
}
extern "C" fn ut_ui_language(_t: This) -> *const c_char {
    let mut g = lock();
    let l = g.session.as_ref().map(|s| s.ui_language.clone()).unwrap_or_else(|| "english".into());
    g.intern(&l)
}
extern "C" fn ut_is_overlay_enabled(_t: This) -> bool {
    lock().session.as_ref().is_some_and(|s| s.overlay_enabled)
}
extern "C" fn ut_is_in_big_picture(_t: This) -> bool {
    lock().session.as_ref().is_some_and(|s| s.big_picture)
}
extern "C" fn ut_is_on_steam_deck(_t: This) -> bool {
    lock().session.as_ref().is_some_and(|s| s.steam_deck)
}

/// Complete an active `ShowGamepadTextInput` request and post `GamepadTextInputDismissed_t`.
///
/// When `submitted` is `true`, `entered` (UTF-8, e.g. Chinese Pinyin-composed text) is
/// stored for `GetEnteredGamepadTextLength` / `GetEnteredGamepadTextInput`.
/// When `submitted` is `false`, `original_text` is preserved untouched and `m_bSubmitted = false`.
pub(crate) fn finish_gamepad_text_input(request_id: u64, app_id: u32, submitted: bool, entered: Option<&str>) {
    let mut g = lock();
    if !g.gamepad_text.active || request_id == 0 || g.gamepad_text.modal_request_id != Some(request_id)
        || app_id == 0 || app_id != g.app_id()
    {
        return;
    }
    let resolved_app_id = app_id;
    let (ok, len) = g.gamepad_text.complete_modal(submitted, entered);
    g.post(cb::GAMEPAD_TEXT_INPUT_DISMISSED, state::gamepad_text_input_dismissed(ok, len, resolved_app_id));
}

/// Dismiss an active `ShowFloatingGamepadTextInput` request and post `FloatingGamepadTextInputDismissed_t`.
pub(crate) fn finish_floating_gamepad_text_input(request_id: u64) -> bool {
    let mut g = lock();
    if !g.gamepad_text.floating_active {
        return false;
    }
    if request_id == 0 || g.gamepad_text.floating_request_id != Some(request_id) {
        return false;
    }
    g.gamepad_text.floating_active = false;
    g.gamepad_text.floating_request_id = None;
    g.post(cb::FLOATING_GAMEPAD_TEXT_INPUT_DISMISSED, vec![0]);
    true
}

fn show_gamepad_text_input_with(
    input_mode: i32,
    line_mode: i32,
    desc: String,
    char_max: u32,
    existing: String,
    send: impl FnOnce(Request) -> Option<Reply>,
) -> bool {
    let request_id = {
        let mut g = lock();
        let id = g.gamepad_text.alloc_request_id();
        g.gamepad_text.begin_modal(id, input_mode, line_mode, desc.clone(), char_max, existing.clone());
        id
    };
    let req = Request::TextInputOpen {
        request_id,
        kind: crate::protocol::TextInputKind::Modal,
        input_mode,
        line_mode,
        description: desc,
        char_max,
        existing_text: existing,
        rect: None,
    };
    if matches!(send(req), Some(Reply::Ok)) {
        true
    } else {
        lock().gamepad_text.abort_modal(request_id);
        false
    }
}

fn show_floating_gamepad_text_input_with(
    keyboard_mode: i32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    send: impl FnOnce(Request) -> Option<Reply>,
) -> bool {
    let request_id = {
        let mut g = lock();
        let id = g.gamepad_text.alloc_request_id();
        g.gamepad_text.begin_floating(id);
        id
    };
    let req = Request::TextInputOpen {
        request_id,
        kind: crate::protocol::TextInputKind::Floating,
        input_mode: 0,
        line_mode: keyboard_mode,
        description: String::new(),
        char_max: 0,
        existing_text: String::new(),
        rect: Some((x, y, width, height)),
    };
    if matches!(send(req), Some(Reply::Ok)) {
        true
    } else {
        lock().gamepad_text.abort_floating(request_id);
        false
    }
}

extern "C" fn ut_show_gamepad_text_input(
    _t: This,
    input_mode: i32,
    line_mode: i32,
    description: *const c_char,
    char_max: u32,
    existing_text: *const c_char,
) -> bool {
    if crate::ipc::target().is_none() {
        return false;
    }
    let desc = unsafe { text(description) };
    let existing = unsafe { text(existing_text) };
    show_gamepad_text_input_with(input_mode, line_mode, desc, char_max, existing, crate::ipc::request)
}

extern "C" fn ut_get_entered_gamepad_text_length(_t: This) -> u32 {
    lock().gamepad_text.entered_text_len()
}

extern "C" fn ut_get_entered_gamepad_text_input(_t: This, out: *mut c_char, len: u32) -> bool {
    if out.is_null() || len == 0 {
        return false;
    }
    let g = lock();
    let Some(entered) = g.gamepad_text.entered_text() else {
        return false;
    };
    copy_out(entered, out, len as usize) > 0
}

extern "C" fn ut_dismiss_gamepad_text_input(_t: This) -> bool {
    let req_id = {
        let mut g = lock();
        if !g.gamepad_text.active {
            return false;
        }
        let id = g.gamepad_text.modal_request_id;
        let app_id = g.app_id();
        let (ok, len) = g.gamepad_text.complete_modal(false, None);
        g.post(cb::GAMEPAD_TEXT_INPUT_DISMISSED, state::gamepad_text_input_dismissed(ok, len, app_id));
        id
    };
    if let Some(request_id) = req_id
        && crate::ipc::target().is_some()
    {
        std::thread::spawn(move || {
            let _ = crate::ipc::request(Request::TextInputDismiss { request_id });
        });
    }
    true
}

extern "C" fn ut_show_floating_gamepad_text_input(
    _t: This,
    keyboard_mode: i32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> bool {
    if crate::ipc::target().is_none() {
        return false;
    }
    show_floating_gamepad_text_input_with(keyboard_mode, x, y, width, height, crate::ipc::request)
}

extern "C" fn ut_dismiss_floating_gamepad_text_input(_t: This) -> bool {
    let Some(request_id) = lock().gamepad_text.floating_request_id else { return false };
    let dismissed = finish_floating_gamepad_text_input(request_id);
    if dismissed && crate::ipc::target().is_some()
    {
        std::thread::spawn(move || {
            let _ = crate::ipc::request(Request::TextInputDismiss { request_id });
        });
    }
    dismissed
}
/// Newer FilterText(context, source, input, output, output size): no
/// filtering, the text goes through unchanged.
extern "C" fn ut_filter_text(_t: This, _ctx: i32, _source: u64, input: *const c_char, out: *mut c_char, len: u32) -> i32 {
    let s = unsafe { text(input) };
    copy_out(&s, out, len as usize);
    0
}

/// Hand a finished call's result to steam_api (used by Steam_GetAPICallResult too).
pub fn call_result(call: u64, buf: *mut u8, size: i32, expected: i32, failed: *mut bool) -> bool {
    let mut g = lock();
    let Some(c) = g.calls.get(&call) else { return false };
    if c.callback != expected {
        put(failed, true);
        return false;
    }
    // A partial browser handle cannot be used for LoadURL or RemoveBrowser.
    // Keep this receipt available for a retry with a full buffer.
    let browser_ready = c.callback == cb::HTML_BROWSER_READY;
    if browser_ready && (buf.is_null() || size < 4) {
        put(failed, true);
        return false;
    }
    let n = c.data.len().min(size.max(0) as usize);
    if !buf.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(c.data.as_ptr(), buf, n) };
    }
    put(failed, c.failed);
    g.calls.remove(&call);
    if browser_ready {
        // Direct polling may finish before the next callback pump.
        g.queue.retain(|(kind, data)| *kind != cb::API_CALL_COMPLETED || !html_ready_notice(data, Some(call)));
    }
    true
}

// ------------------------------------------------------------- ISteamApps

extern "C" fn a_game_language(_t: This) -> *const c_char {
    let mut g = lock();
    let l = g.session.as_ref().map(|s| s.game_language.clone()).unwrap_or_else(|| "english".into());
    g.intern(&l)
}
fn available_languages(session: &Session) -> String {
    if session.available_game_languages.is_empty() {
        return session.game_language.clone();
    }
    session.available_game_languages.join(",")
}

extern "C" fn a_available_languages(_t: This) -> *const c_char {
    let mut g = lock();
    let value = g.session.as_ref().map(available_languages).unwrap_or_else(|| "english".into());
    g.intern(&value)
}

extern "C" fn a_owns(_t: This, app: u32) -> bool {
    with_session(|s| s.app_id == app || s.owned.contains(&app)).unwrap_or(false)
}
extern "C" fn a_has_dlc(_t: This, app: u32) -> bool {
    with_session(|s| s.dlc.iter().any(|d| d.0 == app)).unwrap_or(false)
}
extern "C" fn a_dlc_count(_t: This) -> i32 {
    with_session(|s| s.dlc.len() as i32).unwrap_or(0)
}
extern "C" fn a_dlc_data(_t: This, i: i32, app: *mut u32, available: *mut bool, name: *mut c_char, len: i32) -> bool {
    let Some(Some((id, n))) = with_session(|s| s.dlc.get(i.max(0) as usize).cloned()) else { return false };
    put(app, id);
    put(available, true);
    copy_out(&n, name, len.max(0) as usize);
    true
}
extern "C" fn a_beta_name(_t: This, buf: *mut c_char, len: i32) -> bool {
    match with_session(|s| s.beta.clone()).filter(|b| !b.is_empty()) {
        Some(b) => {
            copy_out(&b, buf, len.max(0) as usize);
            true
        }
        None => false,
    }
}
extern "C" fn a_install_dir(_t: This, app: u32, buf: *mut c_char, len: u32) -> u32 {
    match with_session(|s| (s.app_id == app).then(|| guest_path(&s.install_dir))).flatten() {
        Some(dir) => copy_out(&dir, buf, len as usize) as u32,
        None => 0,
    }
}
extern "C" fn a_installed(_t: This, app: u32) -> bool {
    lock().app_id() == app
}
extern "C" fn a_build_id(_t: This) -> i32 {
    with_session(|s| s.build_id as i32).unwrap_or(0)
}

// ---------------------------------------------------------- ISteamFriends

extern "C" fn fr_persona_name(_t: This) -> *const c_char {
    let mut g = lock();
    let n = g.session.as_ref().map(|s| s.persona_name.clone()).unwrap_or_default();
    g.intern(&n)
}
extern "C" fn fr_my_state(_t: This) -> i32 {
    with_session(|s| if s.offline { 0 } else { 1 }).unwrap_or(0)
}

/// EFriendFlags: 0x04 friends, 0x08 requests to you, 0x80 requests you sent.
fn flag_match(relationship: u32, flags: i32) -> bool {
    let want = match relationship {
        3 => 0x04,
        2 => 0x08,
        4 => 0x80,
        1 => 0x20,
        5 => 0x40,
        _ => 0,
    };
    want & flags != 0
}

fn friends_matching(g: &Global, flags: i32) -> Vec<u64> {
    g.session.as_ref().map(|s| s.friends.iter().filter(|f| flag_match(f.relationship, flags)).map(|f| f.steam_id).collect()).unwrap_or_default()
}

extern "C" fn fr_count(_t: This, flags: i32) -> i32 {
    friends_matching(&lock(), flags).len() as i32
}
#[cfg(windows)]
extern "C" fn fr_by_index(_t: This, ret: *mut u64, i: i32, flags: i32) -> *mut u64 {
    let id = friends_matching(&lock(), flags).get(i.max(0) as usize).copied().unwrap_or(0);
    put(ret, id);
    ret
}

#[cfg(unix)]
extern "C" fn fr_by_index(_t: This, i: i32, flags: i32) -> crate::vt::CSteamID {
    let id = friends_matching(&lock(), flags).get(i.max(0) as usize).copied().unwrap_or(0);
    crate::vt::CSteamID(id)
}
extern "C" fn fr_relationship(_t: This, id: u64) -> i32 {
    with_session(|s| s.friends.iter().find(|f| f.steam_id == id).map(|f| f.relationship as i32).unwrap_or(0)).unwrap_or(0)
}
fn friend_persona_state(s: &Session, id: u64) -> i32 {
    if s.offline {
        return 0;
    }
    if id == s.steam_id {
        1
    } else {
        s.friends.iter().find(|f| f.steam_id == id).map(|f| f.state as i32).unwrap_or(0)
    }
}

fn friend_game_played(s: &Session, id: u64) -> u32 {
    if id == s.steam_id {
        s.app_id
    } else if s.offline {
        0
    } else {
        s.friends.iter().find(|f| f.steam_id == id).map(|f| f.game).unwrap_or(0)
    }
}

extern "C" fn fr_state(_t: This, id: u64) -> i32 {
    with_session(|s| friend_persona_state(s, id)).unwrap_or(0)
}
extern "C" fn fr_name(_t: This, id: u64) -> *const c_char {
    let mut name = with_session(|s| if id == s.steam_id { s.persona_name.clone() } else { s.friends.iter().find(|f| f.steam_id == id).map(|f| f.name.clone()).unwrap_or_default() })
        .unwrap_or_default();
    // Not a friend: the name Steam sent with a shared lobby's members.
    // (Lobbies lock before the global state, so ask with it released.)
    if name.is_empty() {
        name = crate::lobby::member_name(id).unwrap_or_default();
    }
    lock().intern(&name)
}
extern "C" fn fr_game_played(_t: This, id: u64, out: *mut u8) -> bool {
    let game = with_session(|s| friend_game_played(s, id)).unwrap_or(0);
    if game == 0 {
        return false;
    }
    if !out.is_null() {
        // FriendGameInfo_t: CGameID, IP, game port, query port, lobby.
        let mut b = Bytes::new(24);
        b.u64(0, game as u64);
        unsafe { std::ptr::copy_nonoverlapping(b.0.as_ptr(), out, 24) };
    }
    true
}
extern "C" fn fr_level(_t: This, id: u64) -> i32 {
    with_session(|s| if id == s.steam_id { s.level as i32 } else { 0 }).unwrap_or(0)
}
extern "C" fn fr_has_friend(_t: This, id: u64, flags: i32) -> bool {
    with_session(|s| s.friends.iter().any(|f| f.steam_id == id && flag_match(f.relationship, flags))).unwrap_or(false)
}
extern "C" fn fr_overlay_web(_t: This, url: *const c_char, _mode: i32) {
    overlay("url".into(), unsafe { text(url) });
}
/// Ask Aurora to open its overlay on a dialog (without blocking the game).
fn overlay(dialog: String, target: String) {
    crate::log!("overlay: {dialog}");
    std::thread::spawn(move || {
        crate::ipc::request(Request::Overlay { dialog, target });
    });
}
extern "C" fn fr_overlay(_t: This, dialog: *const c_char) {
    overlay(unsafe { text(dialog) }.to_lowercase(), String::new());
}
extern "C" fn fr_set_played_with(_t: This, user: u64) {
    if user == 0 {
        return;
    }
    std::thread::spawn(move || {
        crate::ipc::request(Request::PlayedWith { steam_id: user });
    });
}
extern "C" fn fr_overlay_user(_t: This, dialog: *const c_char, user: u64) {
    overlay(format!("user:{}", unsafe { text(dialog) }.to_lowercase()), user.to_string());
}
extern "C" fn fr_overlay_invite(_t: This, lobby: u64) {
    overlay("invite".into(), lobby.to_string());
}
extern "C" fn fr_overlay_invite_connect(_t: This, connect: *const c_char) {
    overlay("invite_connect".into(), unsafe { text(connect) });
}
/// InviteUserToGame: an invite link in chat (what reaches official clients).
extern "C" fn fr_invite_to_game(_t: This, friend: u64, connect: *const c_char) -> bool {
    let connect = unsafe { text(connect) };
    crate::log!("invite {friend} with {connect:?}");
    std::thread::spawn(move || {
        crate::ipc::request(Request::GameInvite { friend, connect });
    });
    friend != 0
}
extern "C" fn fr_overlay_store(_t: This, app: u32, _flag: i32) {
    overlay("url".into(), format!("https://store.steampowered.com/app/{app}/"));
}
extern "C" fn fr_set_rich_presence(_t: This, key: *const c_char, value: *const c_char) -> bool {
    let (k, v) = unsafe { (text(key), text(value)) };
    if k.is_empty() || k.len() > 64 || v.len() > 256 {
        return false;
    }
    {
        let mut g = lock();
        g.rich.retain(|(kk, _)| *kk != k);
        if !v.is_empty() {
            if g.rich.len() >= 30 {
                return false;
            }
            g.rich.push((k, v));
        }
    }
    send_rich_presence();
    true
}
extern "C" fn fr_clear_rich_presence(_t: This) {
    lock().rich.clear();
    send_rich_presence();
}
extern "C" fn fr_rich_presence(_t: This, id: u64, key: *const c_char) -> *const c_char {
    let k = unsafe { text(key) };
    let mut g = lock();
    let v = if id == g.me() { g.rich.iter().find(|(kk, _)| kk.eq_ignore_ascii_case(&k)).map(|(_, v)| v.clone()).unwrap_or_default() } else { String::new() };
    g.intern(&v)
}
extern "C" fn fr_rich_presence_count(_t: This, id: u64) -> i32 {
    let g = lock();
    if id == g.me() { g.rich.len() as i32 } else { 0 }
}
extern "C" fn fr_rich_presence_key(_t: This, id: u64, i: i32) -> *const c_char {
    let mut g = lock();
    let k = if id == g.me() { g.rich.get(i.max(0) as usize).map(|(k, _)| k.clone()).unwrap_or_default() } else { String::new() };
    g.intern(&k)
}

/// Rich presence goes up in the background, newest state last.
fn send_rich_presence() {
    static WORKER: std::sync::OnceLock<std::sync::mpsc::SyncSender<()>> = std::sync::OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || while rx.recv().is_ok() {
            let pairs = lock().rich.clone();
            let _ = crate::ipc::request(Request::RichPresence { pairs });
        });
        tx
    });
    let _ = worker.try_send(());
}

// -------------------------------------------------------- ISteamUserStats

extern "C" fn st_request_current(_t: This) -> bool {
    let mut g = lock();
    let Some(scope @ (app, me, _)) = g.stats_scope() else { return false };
    // Never replace uncommitted game edits. A subsequent request when clean
    // performs a fresh read rather than replaying startup data indefinitely.
    if !g.stats.clean_for_refresh() || g.session.as_ref().is_some_and(|s| s.offline) {
        let result = if g.stats.loaded { state::RESULT_OK } else { state::RESULT_FAIL };
        g.post(cb::USER_STATS_RECEIVED, state::user_stats_received(app, result, me));
        return true;
    }
    if g.stats.refresh_ticket.is_some() { return true; }
    let ticket = g.new_call();
    g.stats.refresh_ticket = Some(ticket);
    drop(g);
    std::thread::spawn(move || {
        let reply = crate::ipc::request(Request::UserStats { steam_id: me });
        finish_stats_refresh(&mut lock(), scope, ticket, reply);
    });
    true
}

fn finish_stats_refresh(g: &mut Global, scope: (u32, u64, u64), ticket: u64, reply: Option<Reply>) {
    if g.stats_scope() != Some(scope) { return; }
    let current = g.stats.refresh_ticket == Some(ticket);
    if current { g.stats.refresh_ticket = None; }
    let code = match reply {
        Some(Reply::Stats { result: Ok(snapshot) }) if current && g.stats.clean_for_refresh() => {
            g.stats.load(&snapshot);
            state::RESULT_OK
        }
        Some(Reply::Stats { result: Ok(_) }) if g.stats.loaded => state::RESULT_OK,
        None => state::RESULT_NO_CONNECTION,
        _ => state::RESULT_FAIL,
    };
    g.post(cb::USER_STATS_RECEIVED, state::user_stats_received(scope.0, code, scope.1));
}
extern "C" fn st_get_int(_t: This, name: *const c_char, out: *mut i32) -> bool {
    let n = unsafe { text(name) };
    match lock().stats.stat(&n) {
        Some(s) if s.def.kind == 1 => {
            put(out, s.value as i32);
            true
        }
        _ => false,
    }
}
extern "C" fn st_get_float(_t: This, name: *const c_char, out: *mut f32) -> bool {
    let n = unsafe { text(name) };
    match lock().stats.stat(&n) {
        Some(s) if s.def.kind == 2 || s.def.kind == 3 => {
            put(out, f32::from_bits(s.value));
            true
        }
        _ => false,
    }
}
fn in_range(v: f64, min: Option<f64>, max: Option<f64>) -> bool {
    min.is_none_or(|m| v >= m) && max.is_none_or(|m| v <= m)
}
extern "C" fn st_set_int(_t: This, name: *const c_char, v: i32) -> bool {
    let n = unsafe { text(name) };
    let mut g = lock();
    let Some(s) = g.stats.stat(&n) else { return false };
    if s.def.kind != 1 || !in_range(v as f64, s.def.min, s.def.max) || (s.def.increment_only && v < s.value as i32) {
        return false;
    }
    s.value = v as u32;
    true
}
extern "C" fn st_set_float(_t: This, name: *const c_char, v: f32) -> bool {
    let n = unsafe { text(name) };
    let mut g = lock();
    let Some(s) = g.stats.stat(&n) else { return false };
    if s.def.kind != 2 || !v.is_finite() || !in_range(v as f64, s.def.min, s.def.max) || (s.def.increment_only && v < f32::from_bits(s.value)) {
        return false;
    }
    s.value = v.to_bits();
    true
}
extern "C" fn st_update_avg(_t: This, name: *const c_char, count: f32, seconds: f64) -> bool {
    let n = unsafe { text(name) };
    let mut g = lock();
    let Some(s) = g.stats.stat(&n) else { return false };
    update_avg_sample(s, count, seconds)
}

fn update_avg_sample(s: &mut state::StatEntry, count: f32, seconds: f64) -> bool {
    if s.def.kind != 3 || !count.is_finite() || !seconds.is_finite() || seconds <= 0.0 {
        return false;
    }
    let window = s.def.avg_window.filter(|w| w.is_finite() && *w > 0.0);
    let prior_weight = window.map_or(s.avg_weight, |w| s.avg_weight.min((w - seconds).max(0.0)));
    let weight = prior_weight + seconds;
    let previous = f32::from_bits(s.value);
    let value = if prior_weight == 0.0 { (f64::from(count) / seconds) as f32 }
        else { ((f64::from(previous) * prior_weight + f64::from(count)) / weight) as f32 };
    if !weight.is_finite() || !value.is_finite() || !in_range(f64::from(value), s.def.min, s.def.max)
        || (s.def.increment_only && value < previous) { return false; }
    s.value = value.to_bits();
    s.avg_weight = window.map_or(weight, |w| w.min(weight));
    true
}

extern "C" fn st_get_ach(_t: This, name: *const c_char, out: *mut bool) -> bool {
    let n = unsafe { text(name) };
    let g = lock();
    match g.stats.ach(&n) {
        Some(i) => {
            put(out, g.stats.achs[i].unlocked);
            true
        }
        None => false,
    }
}
extern "C" fn st_get_ach_time(_t: This, name: *const c_char, out: *mut bool, time: *mut u32) -> bool {
    let n = unsafe { text(name) };
    let g = lock();
    match g.stats.ach(&n) {
        Some(i) => {
            put(out, g.stats.achs[i].unlocked);
            put(time, g.stats.achs[i].time);
            true
        }
        None => false,
    }
}
extern "C" fn st_set_ach(_t: This, name: *const c_char) -> bool {
    set_ach(name, true)
}
extern "C" fn st_clear_ach(_t: This, name: *const c_char) -> bool {
    set_ach(name, false)
}
fn set_ach(name: *const c_char, on: bool) -> bool {
    let n = unsafe { text(name) };
    let mut g = lock();
    match g.stats.ach(&n) {
        Some(i) => {
            g.stats.set_ach(i, on);
            crate::log!("achievement {n} -> {on}");
            true
        }
        None => false,
    }
}
extern "C" fn st_ach_attr(_t: This, name: *const c_char, key: *const c_char) -> *const c_char {
    let (n, k) = unsafe { (text(name), text(key)) };
    let mut g = lock();
    let v = g
        .stats
        .ach(&n)
        .map(|i| {
            let a = &g.stats.achs[i].def;
            match k.as_str() {
                "name" => a.display_name.clone(),
                "desc" => a.description.clone(),
                "hidden" => if a.hidden { "1" } else { "0" }.to_string(),
                _ => String::new(),
            }
        })
        .unwrap_or_default();
    g.intern(&v)
}
extern "C" fn st_indicate_progress(_t: This, name: *const c_char, cur: u32, max: u32) -> bool {
    let n = unsafe { text(name) };
    let mut g = lock();
    let Some(i) = g.stats.ach(&n) else { return false };
    if g.stats.achs[i].unlocked {
        return false;
    }
    let app = g.app_id();
    let data = achievement_stored(app, &g.stats.achs[i].def.name, cur, max);
    g.post(cb::USER_ACHIEVEMENT_STORED, data);
    true
}
extern "C" fn st_num_achs(_t: This) -> u32 {
    lock().stats.achs.len() as u32
}
extern "C" fn st_ach_name(_t: This, i: u32) -> *const c_char {
    let mut g = lock();
    let n = g.stats.achs.get(i as usize).map(|a| a.def.name.clone());
    match n {
        Some(n) => g.intern(&n),
        None => std::ptr::null(),
    }
}

/// UserAchievementStored_t: game id, group flag, name[128], progress.
fn achievement_stored(app: u32, name: &str, cur: u32, max: u32) -> Vec<u8> {
    let mut b = Bytes::new(152);
    b.u64(0, app as u64).str(9, 128, name).u32(140, cur).u32(144, max);
    b.0
}

/// UserStatsStored_t: game id, result.
fn stats_stored(app: u32, result: i32) -> Vec<u8> {
    let mut b = Bytes::new(16);
    b.u64(0, app as u64).i32(8, result);
    b.0
}

extern "C" fn st_store(_t: This) -> bool {
    store_stats()
}

/// Apply a `StoreStats` IPC reply to in-process stats state.
///
/// Honesty boundary: only mark stats/achievements as synced to Steam and emit
/// `USER_ACHIEVEMENT_STORED` / toast notifications when Steam confirmed the
/// write (`eresult == RESULT_OK && synced`). Offline/failed writes keep local
/// state un-synced and report the honest non-OK EResult.
fn apply_store_stats_reply(
    g: &mut Global,
    changes: &[(u32, u32)],
    reply: Option<Reply>,
) -> Vec<crate::protocol::AchievementToast> {
    let app = g.app_id();
    g.stats.storing = false;
    let mut unlocked_toasts = Vec::new();
    match reply {
        Some(Reply::Stored { eresult, crc, synced: true, ref reverted }) if eresult == state::RESULT_OK && reverted.is_empty() => {
            g.stats.crc = crc;
            for (id, v) in changes {
                if let Some(s) = g.stats.stats.iter_mut().find(|s| s.def.id == *id) {
                    s.stored = *v;
                }
            }
            let mut unlocked = Vec::new();
            for a in g.stats.achs.iter_mut() {
                let Some((_, v)) = changes.iter().find(|(id, _)| *id == a.def.block) else { continue };
                let Some(bits) = v.checked_shr(a.def.bit) else { continue };
                let on = bits & 1 == 1;
                if on && !a.stored {
                    unlocked.push(a.def.name.clone());
                    let title = if a.def.display_name.is_empty() { &a.def.name } else { &a.def.display_name };
                    unlocked_toasts.push(crate::protocol::AchievementToast {
                        title: title.chars().take(256).collect(),
                        icon: a.def.icon.rsplit('/').next().unwrap_or("").chars().take(80).collect(),
                    });
                }
                a.stored = on;
            }
            for name in unlocked {
                crate::log!("achievement {name} stored");
                g.post(cb::USER_ACHIEVEMENT_STORED, achievement_stored(app, &name, 0, 0));
            }
            g.post(cb::USER_STATS_STORED, stats_stored(app, state::RESULT_OK));
        }
        Some(Reply::Stored { eresult: 8, crc, synced: false, reverted }) if !reverted.is_empty() => {
            g.stats.crc = crc;
            for (id, remote) in reverted {
                if let Some(s) = g.stats.stats.iter_mut().find(|s| s.def.id == id) {
                    // Preserve a newer game edit made while the rejected batch was in flight.
                    let Some(&(_, acked_input)) = changes.iter().find(|r| r.0 == id) else { continue };
                    if s.value == acked_input {
                        s.value = remote;
                        s.avg_weight = s.def.avg_window.filter(|_| s.def.kind == 3 && remote != s.def.default).unwrap_or(0.0);
                    }
                    s.stored = remote;
                    for a in g.stats.achs.iter_mut().filter(|a| a.def.block == id) {
                        let Some(bits) = remote.checked_shr(a.def.bit) else { continue };
                        a.stored = bits & 1 != 0;
                        a.unlocked = s.value.checked_shr(a.def.bit).is_some_and(|v| v & 1 != 0);
                        if !a.unlocked { a.time = 0; }
                    }
                }
            }
            g.post(cb::USER_STATS_STORED, stats_stored(app, 8));
        }
        other => {
            crate::log!("storing stats did not sync to Steam: {other:?}");
            let code = match other {
                Some(Reply::Stored { eresult, .. }) if eresult != state::RESULT_OK => eresult,
                _ => state::RESULT_NO_CONNECTION,
            };
            g.post(cb::USER_STATS_STORED, stats_stored(app, code));
        }
    }
    unlocked_toasts
}

fn store_stats() -> bool {
    store_stats_for(None)
}

fn store_stats_for(expected: Option<(u32, u64, u64)>) -> bool {
    let (changes, crc, reset, scope) = {
        let mut g = lock();
        let Some(scope) = g.stats_scope() else { return false };
        if expected.is_some_and(|e| e != scope) || !g.stats.loaded {
            return false;
        }
        if g.stats.storing {
            g.stats.store_again = true;
            return true;
        }
        let changes: Vec<(u32, u32)> = g.stats.stats.iter().filter(|s| s.value != s.stored).map(|s| (s.def.id, s.value)).collect();
        let reset = std::mem::take(&mut g.stats.reset);
        if changes.is_empty() && !reset {
            let app = g.app_id();
            g.post(cb::USER_STATS_STORED, stats_stored(app, state::RESULT_OK));
            return true;
        }
        g.stats.storing = true;
        g.stats.refresh_ticket = None; // older async reads must not overwrite this write
        (changes, g.stats.crc, reset, scope)
    };
    crate::log!("storing {} stat(s)", changes.len());
    std::thread::spawn(move || {
        let reply = crate::ipc::request(Request::StoreStats { stats: changes.clone(), crc, reset });
        let (unlocked_toasts, again) = {
            let mut g = lock();
            if g.stats_scope() != Some(scope) { return; }
            if reset && !matches!(&reply, Some(Reply::Stored { eresult: state::RESULT_OK, synced: true, .. })
                | Some(Reply::Stored { eresult: 8, .. })) { g.stats.reset = true; }
            let confirmed = matches!(&reply, Some(Reply::Stored { eresult: state::RESULT_OK, synced: true, reverted, .. }) if reverted.is_empty());
            let toasts = apply_store_stats_reply(&mut g, &changes, reply);
            // A second call while the first is in flight may cover later edits.
            // Never spontaneously resubmit the identical rejected/uncertain batch.
            let waiting = std::mem::take(&mut g.stats.store_again);
            let newer = g.stats.stats.iter().any(|s| s.value != s.stored && !changes.contains(&(s.def.id, s.value)));
            let again = waiting && (confirmed || newer);
            (toasts, again)
        };
        if again {
            store_stats_for(Some(scope));
        }
        // A notification can fail independently of the stats write. Batch it
        // separately to stay below the IPC request size limit.
        for unlocks in unlocked_toasts.chunks(32) {
            if lock().stats_scope() != Some(scope) { break; }
            if !matches!(crate::ipc::request(Request::AchievementsUnlocked { unlocks: unlocks.to_vec() }), Some(Reply::Ok)) {
                // Do not retry an ambiguous notification (it could duplicate a toast).
                crate::log!("achievement toast delivery was not confirmed");
            }
        }
    });
    true
}

extern "C" fn st_request_user(_t: This, user: u64) -> u64 {
    let mut g = lock();
    let Some(scope @ (app, me, _)) = g.stats_scope() else { return 0 };
    if user == 0 { return 0; }
    let call = g.new_call();
    if user == me && g.stats.loaded {
        g.complete(call, cb::USER_STATS_RECEIVED, state::user_stats_received(app, state::RESULT_OK, user), false);
        return call;
    }
    g.stats.user_reads.insert(user, call);
    drop(g);
    std::thread::spawn(move || {
        let reply = crate::ipc::request(Request::UserStats { steam_id: user });
        let mut g = lock();
        if g.stats_scope() != Some(scope) { return; }
        // The newer request owns the cache; complete the older handle without
        // replacing its successor's snapshot or broadcasting stale stats.
        if g.stats.user_reads.get(&user) != Some(&call) {
            g.complete(call, cb::USER_STATS_RECEIVED, state::user_stats_received(app, state::RESULT_FAIL, user), false);
            return;
        }
        g.stats.user_reads.remove(&user);
        let result = match reply {
            Some(Reply::Stats { result: Ok(snapshot) }) => {
                if user == me {
                    if !g.stats.loaded && g.stats.clean_for_refresh() { g.stats.load(&snapshot); }
                } else {
                    g.other_stats.insert(user, snapshot);
                }
                state::RESULT_OK
            }
            failed => {
                g.other_stats.remove(&user);
                if failed.is_none() { state::RESULT_NO_CONNECTION } else { state::RESULT_FAIL }
            }
        };
        let data = state::user_stats_received(app, result, user);
        g.complete(call, cb::USER_STATS_RECEIVED, data.clone(), false);
        g.post(cb::USER_STATS_RECEIVED, data);
    });
    call
}

/// Look at another user's (or our own) loaded stats.
fn user_stat<R>(user: u64, name: &str, f: impl FnOnce(u8, u32) -> R) -> Option<R> {
    let mut g = lock();
    if user == g.me() {
        let s = g.stats.stat(name)?;
        return Some(f(s.def.kind, s.value));
    }
    let s = g.other_stats.get(&user)?.stats.iter().find(|s| s.kind != 4 && s.name.eq_ignore_ascii_case(name))?;
    Some(f(s.kind, s.value))
}
fn user_ach(user: u64, name: &str) -> Option<(bool, u32)> {
    let g = lock();
    if user == g.me() {
        let i = g.stats.ach(name)?;
        return Some((g.stats.achs[i].unlocked, g.stats.achs[i].time));
    }
    let a = g.other_stats.get(&user)?.achievements.iter().find(|a| a.name.eq_ignore_ascii_case(name))?;
    Some((a.unlocked, a.unlock_time))
}
extern "C" fn st_user_int(_t: This, user: u64, name: *const c_char, out: *mut i32) -> bool {
    let n = unsafe { text(name) };
    match user_stat(user, &n, |kind, v| (kind == 1).then_some(v as i32)).flatten() {
        Some(v) => {
            put(out, v);
            true
        }
        None => false,
    }
}
extern "C" fn st_user_float(_t: This, user: u64, name: *const c_char, out: *mut f32) -> bool {
    let n = unsafe { text(name) };
    match user_stat(user, &n, |kind, v| (kind == 2 || kind == 3).then_some(f32::from_bits(v))).flatten() {
        Some(v) => {
            put(out, v);
            true
        }
        None => false,
    }
}
extern "C" fn st_user_ach(_t: This, user: u64, name: *const c_char, out: *mut bool) -> bool {
    let n = unsafe { text(name) };
    match user_ach(user, &n) {
        Some((on, _)) => {
            put(out, on);
            true
        }
        None => false,
    }
}
extern "C" fn st_user_ach_time(_t: This, user: u64, name: *const c_char, out: *mut bool, time: *mut u32) -> bool {
    let n = unsafe { text(name) };
    match user_ach(user, &n) {
        Some((on, t)) => {
            put(out, on);
            put(time, t);
            true
        }
        None => false,
    }
}
extern "C" fn st_reset(_t: This, achievements_too: bool) -> bool {
    let mut g = lock();
    if !g.stats.loaded {
        return false;
    }
    for s in g.stats.stats.iter_mut().filter(|s| s.def.kind != 4) {
        s.value = s.def.default;
        s.avg_weight = 0.0;
    }
    if achievements_too {
        for i in 0..g.stats.achs.len() {
            g.stats.set_ach(i, false);
        }
    }
    g.stats.reset = true;
    true
}

extern "C" fn st_attach_ugc(_t: This, lb: u64, _ugc: u64) -> u64 {
    let mut b = Bytes::new(16);
    b.u64(0, lb).i32(8, state::RESULT_FAIL);
    lock().call_now(cb::LEADERBOARD_UGC_SET, b.0)
}
extern "C" fn st_current_players(_t: This) -> u64 {
    let call = lock().new_call();
    std::thread::spawn(move || {
        let count = match crate::ipc::request(Request::CurrentPlayers) {
            Some(Reply::Players { count }) => count,
            _ => None,
        };
        let mut b = Bytes::new(8);
        b.u8(0, count.is_some() as u8).i32(4, count.unwrap_or(0));
        lock().complete(call, cb::NUMBER_OF_CURRENT_PLAYERS, b.0, false);
    });
    call
}
extern "C" fn st_global_stats(_t: This, _days: i32) -> u64 {
    let mut g = lock();
    let mut b = Bytes::new(16);
    b.u64(0, g.app_id() as u64).i32(8, state::RESULT_FAIL);
    g.call_now(cb::GLOBAL_STATS_RECEIVED, b.0)
}

// ---------------------------------------------------- ISteamRemoteStorage

/// `<Steam>/userdata/<account>/<app>/remote`: where Steam keeps a game's
/// cloud files; Aurora syncs this folder before and after playing.
fn remote_dir() -> Option<PathBuf> {
    user_dir().map(|d| d.join("remote"))
}

/// A cloud file name as a path inside the remote folder (no escaping it).
fn remote_path(name: *const c_char) -> Option<PathBuf> {
    let n = unsafe { text(name) }.replace('\\', "/");
    if n.is_empty() || n.starts_with('/') || n.contains(':') || n.split('/').any(|p| p == ".." || p.is_empty()) {
        return None;
    }
    let mut path = remote_dir()?;
    for segment in n.split('/') {
        path.push(segment);
    }
    Some(path)
}

fn write_file(path: &std::path::Path, data: &[u8]) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Write next to it, then swap in, so a crash never leaves half a save.
    let tmp = path.with_extension("steaminrust-tmp");
    std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path)).is_ok()
}

pub(crate) fn slice<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, len) } }
}

extern "C" fn rs_write(_t: This, name: *const c_char, data: *const u8, len: i32) -> bool {
    let Some(path) = remote_path(name) else { return false };
    if len < 0 {
        return false;
    }
    write_file(&path, slice(data, len as usize))
}
extern "C" fn rs_read(_t: This, name: *const c_char, buf: *mut u8, len: i32) -> i32 {
    let Some(data) = remote_path(name).and_then(|p| std::fs::read(p).ok()) else { return 0 };
    let n = data.len().min(len.max(0) as usize);
    if !buf.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, n) };
    }
    n as i32
}
extern "C" fn rs_write_async(_t: This, name: *const c_char, data: *const u8, len: u32) -> u64 {
    let ok = remote_path(name).is_some_and(|p| write_file(&p, slice(data, len as usize)));
    let mut b = Bytes::new(4);
    b.i32(0, if ok { state::RESULT_OK } else { state::RESULT_FAIL });
    lock().call_now(cb::REMOTE_STORAGE_FILE_WRITE_ASYNC_COMPLETE, b.0)
}
extern "C" fn rs_read_async(_t: This, name: *const c_char, offset: u32, len: u32) -> u64 {
    let data = remote_path(name).and_then(|p| std::fs::read(p).ok());
    let mut g = lock();
    let call = g.new_call();
    let mut b = Bytes::new(24);
    b.u64(0, call);
    match data {
        Some(d) if (offset as usize) <= d.len() => {
            let end = (offset as usize + len as usize).min(d.len());
            let part = d[offset as usize..end].to_vec();
            b.i32(8, state::RESULT_OK).u32(12, offset).u32(16, part.len() as u32);
            g.read_results.insert(call, part);
        }
        _ => {
            b.i32(8, state::RESULT_FILE_NOT_FOUND);
        }
    }
    g.complete(call, cb::REMOTE_STORAGE_FILE_READ_ASYNC_COMPLETE, b.0, false);
    call
}
extern "C" fn rs_read_async_complete(_t: This, call: u64, buf: *mut u8, len: u32) -> bool {
    let Some(data) = lock().read_results.remove(&call) else { return false };
    if buf.is_null() || (len as usize) < data.len() {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
    true
}
extern "C" fn rs_delete(_t: This, name: *const c_char) -> bool {
    remote_path(name).is_some_and(|p| std::fs::remove_file(p).is_ok())
}
extern "C" fn rs_share(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    let mut b = Bytes::new(280);
    b.i32(0, state::RESULT_FAIL).str(16, 260, &n);
    lock().call_now(cb::REMOTE_STORAGE_FILE_SHARE_RESULT, b.0)
}
extern "C" fn rs_stream_open(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    if remote_path(name).is_none() {
        return u64::MAX;
    }
    let mut g = lock();
    let h = g.next_handle;
    g.next_handle += 1;
    g.streams.insert(h, (n, Vec::new()));
    h
}
extern "C" fn rs_stream_write(_t: This, h: u64, data: *const u8, len: i32) -> bool {
    let mut g = lock();
    match g.streams.get_mut(&h) {
        Some((_, buf)) if len >= 0 => {
            buf.extend_from_slice(slice(data, len as usize));
            true
        }
        _ => false,
    }
}
extern "C" fn rs_stream_close(_t: This, h: u64) -> bool {
    let Some((name, data)) = lock().streams.remove(&h) else { return false };
    let Ok(c) = std::ffi::CString::new(name) else { return false };
    remote_path(c.as_ptr()).is_some_and(|p| write_file(&p, &data))
}
extern "C" fn rs_stream_cancel(_t: This, h: u64) -> bool {
    lock().streams.remove(&h).is_some()
}
extern "C" fn rs_exists(_t: This, name: *const c_char) -> bool {
    remote_path(name).is_some_and(|p| p.is_file())
}
extern "C" fn rs_size(_t: This, name: *const c_char) -> i32 {
    remote_path(name).and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len().min(i32::MAX as u64) as i32).unwrap_or(0)
}
extern "C" fn rs_timestamp(_t: This, name: *const c_char) -> i64 {
    remote_path(name)
        .and_then(|p| std::fs::metadata(p).ok()?.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn list_remote() -> Vec<(String, i32)> {
    fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<(String, i32)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else if let (Ok(rel), Ok(m)) = (p.strip_prefix(base), e.metadata()) {
                if p.extension().is_some_and(|x| x == "steaminrust-tmp") {
                    continue;
                }
                out.push((rel.to_string_lossy().replace('\\', "/"), m.len().min(i32::MAX as u64) as i32));
            }
        }
    }
    let mut out = Vec::new();
    if let Some(dir) = remote_dir() {
        walk(&dir, &dir, &mut out);
    }
    out.sort();
    out
}

extern "C" fn rs_count(_t: This) -> i32 {
    let files = list_remote();
    let mut g = lock();
    g.files = files.into_iter().filter_map(|(n, s)| Some((std::ffi::CString::new(n).ok()?, s))).collect();
    g.files.len() as i32
}
extern "C" fn rs_name_and_size(_t: This, i: i32, size: *mut i32) -> *const c_char {
    if lock().files.is_empty() {
        rs_count(_t);
    }
    let mut g = lock();
    let Some((name, s)) = g.files.get(i.max(0) as usize).map(|(n, s)| (n.to_string_lossy().into_owned(), *s)) else {
        put(size, 0);
        return c"".as_ptr();
    };
    put(size, s);
    g.intern(&name)
}
extern "C" fn rs_quota(_t: This, total: *mut u64, available: *mut u64) -> bool {
    let (quota, free) = quota();
    put(total, quota);
    put(available, free);
    true
}
/// GetQuota before STEAMREMOTESTORAGE_INTERFACE_VERSION014 took int32
/// pointers: writing 8 bytes there smashed the game's stack (Alien:
/// Isolation crashed in its first Steam callback).
extern "C" fn rs_quota32(_t: This, total: *mut i32, available: *mut i32) -> bool {
    let (quota, free) = quota();
    put(total, quota.min(i32::MAX as u64) as i32);
    put(available, free.min(i32::MAX as u64) as i32);
    true
}
fn quota() -> (u64, u64) {
    let used: u64 = list_remote().iter().map(|(_, s)| *s as u64).sum();
    let quota = 1u64 << 30;
    (quota, quota.saturating_sub(used))
}

// -------------------------------------------------- ISteamNetworkingUtils

extern "C" fn nu_timestamp(_t: This) -> i64 {
    lock().started.elapsed().as_micros() as i64 + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_language_list_and_selection_are_distinct() {
        let session = Session {
            game_language: "japanese".into(),
            available_game_languages: vec!["english".into(), "japanese".into(), "schinese".into()],
            ..Default::default()
        };
        assert_eq!(available_languages(&session), "english,japanese,schinese");
        let mut old = serde_json::to_value(&session).unwrap();
        old.as_object_mut().unwrap().remove("available_game_languages");
        assert_eq!(available_languages(&serde_json::from_value(old).unwrap()), "japanese");
    }

    #[test]
    fn friend_flags() {
        assert!(flag_match(3, 0x04));
        assert!(!flag_match(3, 0x08));
        assert!(flag_match(2, 0xFFFF));
    }

    #[test]
    fn copy_out_truncates() {
        let mut buf = [1 as c_char; 4];
        assert_eq!(copy_out("hello", buf.as_mut_ptr(), 4), 4);
        assert_eq!(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(), "hel");
    }

    #[test]
    fn copy_out_preserves_multibyte_utf8_boundaries() {
        // "你好世界" = 12 UTF-8 bytes (3 bytes per Hanzi).
        let text = "你好世界";
        for (cap, expected, expected_written) in [
            (1usize, "", 1usize),
            (2, "", 1),
            (3, "", 1),
            (4, "你", 4),
            (5, "你", 4),
            (6, "你", 4),
            (7, "你好", 7),
            (13, "你好世界", 13),
        ] {
            let mut buf = vec![0x7f as c_char; cap];
            assert_eq!(copy_out(text, buf.as_mut_ptr(), cap), expected_written);
            assert_eq!(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap(), expected);
        }
        // 4-byte emoji boundary: "a😀b" = 1 + 4 + 1 = 6 bytes.
        let mut emoji_buf = [0x7f as c_char; 5];
        assert_eq!(copy_out("a😀b", emoji_buf.as_mut_ptr(), 5), 2);
        assert_eq!(unsafe { CStr::from_ptr(emoji_buf.as_ptr()) }.to_str().unwrap(), "a");
        assert_eq!(copy_out(text, std::ptr::null_mut(), 16), 0);
        assert_eq!(copy_out(text, emoji_buf.as_mut_ptr(), 0), 0);
    }

    #[test]
    fn gamepad_text_input_submit_cancel_utf8_and_floating_callbacks() {
        use std::ffi::CString;
        let _guard = state::TEST_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let this = std::ptr::null_mut();

        // 1. Resolve all SteamUtils capability gates and gamepad text input entry points.
        for name in [
            "IsOverlayEnabled",
            "IsSteamInBigPictureMode",
            "IsSteamRunningOnSteamDeck",
            "ShowGamepadTextInput",
            "GetEnteredGamepadTextLength",
            "GetEnteredGamepadTextInput",
            "ShowFloatingGamepadTextInput",
            "DismissFloatingGamepadTextInput",
            "DismissGamepadTextInput",
        ] {
            assert!(imp("ISteamUtils", name).is_some(), "missing ISteamUtils::{name}");
        }

        // 1b. Capability gates reflect live Session flags honestly.
        {
            let mut g = lock();
            g.session = Some(Session {
                app_id: 553420,
                overlay_enabled: true,
                big_picture: true,
                steam_deck: true,
                ..Default::default()
            });
        }
        assert!(ut_is_overlay_enabled(this));
        assert!(ut_is_in_big_picture(this));
        assert!(ut_is_on_steam_deck(this));
        {
            let mut g = lock();
            g.session = Some(Session {
                app_id: 553420,
                overlay_enabled: false,
                big_picture: false,
                steam_deck: false,
                ..Default::default()
            });
        }
        assert!(!ut_is_overlay_enabled(this));
        assert!(!ut_is_in_big_picture(this));
        assert!(!ut_is_on_steam_deck(this));

        // 1c. Without IPC target or on host rejection, Show* MUST return false (never hang the game).
        let desc = CString::new("角色名称").unwrap();
        let original = CString::new("原始玩家").unwrap();
        if crate::ipc::target().is_none() {
            assert!(!ut_show_gamepad_text_input(this, 0, 0, desc.as_ptr(), 8, original.as_ptr()));
            assert!(!ut_show_floating_gamepad_text_input(this, 0, 100, 200, 320, 48));
        }
        assert!(!show_gamepad_text_input_with(0, 0, "角色名称".into(), 8, "原始玩家".into(), |_| None));
        assert!(!show_gamepad_text_input_with(0, 0, "角色名称".into(), 8, "原始玩家".into(), |_| {
            Some(Reply::Err { message: "rejected".into() })
        }));
        assert!(!show_floating_gamepad_text_input_with(0, 100, 200, 320, 48, |_| None));

        // 2. Submit Chinese Pinyin-composed UTF-8 text -> callback with submitted = true & UTF-8 byte length.
        {
            let mut g = lock();
            g.queue.retain(|(k, _)| {
                *k != cb::GAMEPAD_TEXT_INPUT_DISMISSED && *k != cb::FLOATING_GAMEPAD_TEXT_INPUT_DISMISSED
            });
            g.gamepad_text = state::GamepadTextInputState::default();
        }
        let mut captured_req = None;
        assert!(show_gamepad_text_input_with(1, 1, "角色名称".into(), 8, "原始玩家".into(), |req| {
            captured_req = Some(req);
            Some(Reply::Ok)
        }));
        let req_id = match captured_req.expect("captured TextInputOpen") {
            Request::TextInputOpen {
                request_id,
                kind,
                input_mode,
                line_mode,
                description,
                char_max,
                existing_text,
                rect,
            } => {
                assert_eq!(kind, crate::protocol::TextInputKind::Modal);
                assert_eq!(input_mode, 1);
                assert_eq!(line_mode, 1);
                assert_eq!(description, "角色名称");
                assert_eq!(char_max, 8);
                assert_eq!(existing_text, "原始玩家");
                assert_eq!(rect, None);
                request_id
            }
            other => panic!("unexpected request: {other:?}"),
        };
        assert_eq!(ut_get_entered_gamepad_text_length(this), 0);

        finish_gamepad_text_input(req_id, 553420, true, Some("你好世界"));
        // "你好世界" is 12 UTF-8 bytes + 1 NUL = 13.
        assert_eq!(ut_get_entered_gamepad_text_length(this), 13);
        let dismissed = {
            let mut g = lock();
            let pos = g.queue.iter().rposition(|(k, _)| *k == cb::GAMEPAD_TEXT_INPUT_DISMISSED).unwrap();
            g.queue.remove(pos).unwrap().1
        };
        assert_eq!(dismissed.len(), 12);
        assert_eq!(dismissed[0], 1); // m_bSubmitted = true
        assert_eq!(u32::from_le_bytes(dismissed[4..8].try_into().unwrap()), 13);
        assert_eq!(u32::from_le_bytes(dismissed[8..12].try_into().unwrap()), 553420);

        // Full buffer receives exact UTF-8 string.
        let mut full = [0 as c_char; 16];
        assert!(ut_get_entered_gamepad_text_input(this, full.as_mut_ptr(), full.len() as u32));
        assert_eq!(unsafe { CStr::from_ptr(full.as_ptr()) }.to_str().unwrap(), "你好世界");

        // Tight mid-character buffer truncates cleanly without splitting UTF-8 or panicking.
        let mut tight = [0 as c_char; 5];
        assert!(ut_get_entered_gamepad_text_input(this, tight.as_mut_ptr(), tight.len() as u32));
        assert_eq!(unsafe { CStr::from_ptr(tight.as_ptr()) }.to_str().unwrap(), "你");
        assert!(!ut_get_entered_gamepad_text_input(this, std::ptr::null_mut(), 16));
        assert!(!ut_get_entered_gamepad_text_input(this, tight.as_mut_ptr(), 0));

        // 3. Cancel / Dismiss emits submitted = false and preserves original text without overwriting buffer.
        assert!(show_gamepad_text_input_with(0, 0, "角色名称".into(), 8, "原始玩家".into(), |_| Some(Reply::Ok)));
        assert!(ut_dismiss_gamepad_text_input(this));
        assert!(!ut_dismiss_gamepad_text_input(this));
        assert_eq!(ut_get_entered_gamepad_text_length(this), 0);
        let cancelled = {
            let mut g = lock();
            assert_eq!(g.gamepad_text.original_text, "原始玩家");
            let pos = g.queue.iter().rposition(|(k, _)| *k == cb::GAMEPAD_TEXT_INPUT_DISMISSED).unwrap();
            g.queue.remove(pos).unwrap().1
        };
        assert_eq!(cancelled[0], 0); // m_bSubmitted = false
        assert_eq!(u32::from_le_bytes(cancelled[4..8].try_into().unwrap()), 0);

        let mut game_buf = [0 as c_char; 32];
        copy_out("原始玩家", game_buf.as_mut_ptr(), game_buf.len());
        assert!(!ut_get_entered_gamepad_text_input(this, game_buf.as_mut_ptr(), game_buf.len() as u32));
        assert_eq!(unsafe { CStr::from_ptr(game_buf.as_ptr()) }.to_str().unwrap(), "原始玩家");

        // 4. Floating keyboard show & dismiss emits FloatingGamepadTextInputDismissed_t (738).
        let mut float_req = None;
        assert!(show_floating_gamepad_text_input_with(0, 100, 200, 320, 48, |req| {
            float_req = Some(req);
            Some(Reply::Ok)
        }));
        match float_req.expect("captured floating TextInputOpen") {
            Request::TextInputOpen { kind, rect, .. } => {
                assert_eq!(kind, crate::protocol::TextInputKind::Floating);
                assert_eq!(rect, Some((100, 200, 320, 48)));
            }
            other => panic!("unexpected floating request: {other:?}"),
        }
        assert!(ut_dismiss_floating_gamepad_text_input(this));
        assert!(!ut_dismiss_floating_gamepad_text_input(this));
        let has_floating_cb = {
            let mut g = lock();
            let pos = g.queue.iter().rposition(|(k, _)| *k == cb::FLOATING_GAMEPAD_TEXT_INPUT_DISMISSED);
            pos.map(|i| g.queue.remove(i)).is_some()
        };
        assert!(has_floating_cb);
        lock().session = None;
    }

    #[test]
    fn avgrate_accepts_valid_weighted_samples_and_preserves_value_on_error() {
        let mut s = state::StatEntry { def: crate::protocol::Stat { kind: 3, avg_window: Some(10.0), ..Default::default() },
            value: 0, stored: 0, avg_weight: 0.0 };
        assert!(update_avg_sample(&mut s, 8.0, 2.0));
        assert_eq!(f32::from_bits(s.value), 4.0);
        assert!(update_avg_sample(&mut s, 4.0, 2.0));
        assert_eq!(f32::from_bits(s.value), 3.0);
        assert!(!update_avg_sample(&mut s, f32::NAN, 2.0));
        assert!(!update_avg_sample(&mut s, 10.0, f64::INFINITY));
        assert_eq!((f32::from_bits(s.value), s.avg_weight), (3.0, 4.0));
    }

    #[test]
    fn callback_layouts() {
        let a = achievement_stored(480, "ACH_WIN", 0, 0);
        assert_eq!(a.len(), 152);
        assert_eq!(&a[9..16], b"ACH_WIN");
        assert_eq!(stats_stored(480, 1).len(), 16);
    }

    #[test]
    fn current_stats_receipts_do_not_write_across_scope_or_local_edits() {
        use crate::protocol::{Stat, Stats};
        let mut g = Global::default();
        g.session = Some(Session { app_id: 480, steam_id: 7, ..Default::default() });
        g.stats.session_epoch = 11;
        let scope = g.stats_scope().unwrap();
        let snapshot = |v| Stats { stats: vec![Stat { id: 1, name: "wins".into(), kind: 1, value: v, ..Default::default() }], ..Default::default() };
        g.stats.load(&snapshot(1));
        g.stats.refresh_ticket = Some(10);
        finish_stats_refresh(&mut g, (480, 7, 10), 10, Some(Reply::Stats { result: Ok(snapshot(8)) }));
        assert_eq!(g.stats.refresh_ticket, Some(10));
        assert!(g.queue.is_empty());
        g.stats.stats[0].value = 9; // edit after the request started
        finish_stats_refresh(&mut g, scope, 10, Some(Reply::Stats { result: Ok(snapshot(8)) }));
        assert_eq!((g.stats.stats[0].value, g.stats.stats[0].stored), (9, 1));
        g.stats.stats[0].stored = 9;
        g.stats.refresh_ticket = Some(12);
        finish_stats_refresh(&mut g, scope, 11, Some(Reply::Stats { result: Ok(snapshot(6)) }));
        assert_eq!(g.stats.stats[0].value, 9);
        assert_eq!(g.stats.refresh_ticket, Some(12));
        finish_stats_refresh(&mut g, scope, 12, Some(Reply::Stats { result: Ok(snapshot(20)) }));
        assert_eq!((g.stats.stats[0].value, g.stats.stats[0].stored), (20, 20));
        assert_eq!(g.stats.refresh_ticket, None);
        g.stats.refresh_ticket = Some(13);
        finish_stats_refresh(&mut g, scope, 13, None);
        let (id, bytes) = g.queue.back().unwrap();
        assert_eq!((*id, i32::from_le_bytes(bytes[8..12].try_into().unwrap())), (cb::USER_STATS_RECEIVED, state::RESULT_NO_CONNECTION));
        assert_eq!(g.stats.stats[0].value, 20);
    }

    #[test]
    fn offline_and_failed_store_stats_never_report_synced_to_steam() {
        use crate::protocol::{Achievement, Stat, Stats};
        let _guard = state::TEST_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let mut g = lock();
        g.queue.clear();
        g.session = Some(Session { app_id: 480, steam_id: 76561198000000001, ..Default::default() });
        g.stats.load(&Stats {
            crc: 10,
            stats: vec![
                Stat { id: 1, name: "Wins".into(), kind: 1, value: 3, ..Default::default() },
                Stat { id: 21, kind: 4, ..Default::default() },
            ],
            achievements: vec![Achievement {
                name: "ACH_WIN".into(),
                block: 21,
                bit: 0,
                display_name: "Winner".into(),
                ..Default::default()
            }],
        });
        g.stats.stats[0].value = 4;
        g.stats.set_ach(0, true);
        let changes = vec![(1, 4), (21, 1)];

        // Offline / unsynced reply (even if a legacy peer sent OK with synced: false)
        // must NOT mark stats/achievements stored or emit unlock toasts.
        let toasts = apply_store_stats_reply(
            &mut g,
            &changes,
            Some(Reply::Stored { eresult: state::RESULT_NO_CONNECTION, crc: 10, synced: false, reverted: vec![] }),
        );
        assert!(toasts.is_empty());
        assert_eq!(g.stats.stats[0].stored, 3);
        assert!(!g.stats.achs[0].stored);
        assert_eq!(g.queue.len(), 1);
        assert_eq!(g.queue[0].0, cb::USER_STATS_STORED);
        assert_eq!(i32::from_le_bytes(g.queue[0].1[8..12].try_into().unwrap()), state::RESULT_NO_CONNECTION);

        g.queue.clear();
        let legacy_unsynced = apply_store_stats_reply(
            &mut g,
            &changes,
            Some(Reply::Stored { eresult: state::RESULT_OK, crc: 10, synced: false, reverted: vec![] }),
        );
        assert!(legacy_unsynced.is_empty());
        assert!(!g.stats.achs[0].stored);
        assert_eq!(i32::from_le_bytes(g.queue[0].1[8..12].try_into().unwrap()), state::RESULT_NO_CONNECTION);

        // Only a confirmed Steam sync marks stats/achievements stored and emits toasts.
        g.queue.clear();
        let synced = apply_store_stats_reply(
            &mut g,
            &changes,
            Some(Reply::Stored { eresult: state::RESULT_OK, crc: 11, synced: true, reverted: vec![] }),
        );
        assert_eq!(synced.len(), 1);
        assert_eq!(synced[0].title, "Winner");
        assert_eq!(g.stats.crc, 11);
        assert_eq!(g.stats.stats[0].stored, 4);
        assert!(g.stats.achs[0].stored);
        // Duplicate confirmations cannot enqueue a second unlock or toast.
        let before = g.queue.iter().filter(|(k, _)| *k == cb::USER_ACHIEVEMENT_STORED).count();
        assert!(apply_store_stats_reply(&mut g, &changes, Some(Reply::Stored {
            eresult: 1, crc: 11, synced: true, reverted: vec![]
        })).is_empty());
        assert_eq!(g.queue.iter().filter(|(k, _)| *k == cb::USER_ACHIEVEMENT_STORED).count(), before);
        assert!(g.queue.iter().any(|(k, _)| *k == cb::USER_ACHIEVEMENT_STORED));
        let stored_cb = g.queue.iter().find(|(k, _)| *k == cb::USER_STATS_STORED).unwrap();
        assert_eq!(i32::from_le_bytes(stored_cb.1[8..12].try_into().unwrap()), state::RESULT_OK);
        g.queue.clear();
        // An authoritative rejection corrects the submitted value, but must not
        // erase a newer local edit or present a second success/unlock callback.
        g.stats.stats[0].value = 7;
        g.stats.set_ach(0, false);
        let rejected = Reply::Stored { eresult: 8, crc: 14, synced: false, reverted: vec![(1, 3), (21, 1)] };
        let decoded = serde_json::from_slice(&serde_json::to_vec(&rejected).unwrap()).unwrap();
        assert!(apply_store_stats_reply(&mut g, &[(1, 6), (21, 0)], Some(decoded)).is_empty());
        assert_eq!((g.stats.stats[0].value, g.stats.stats[0].stored, g.stats.crc), (7, 3, 14));
        assert!(g.stats.achs[0].stored && g.stats.achs[0].unlocked);
        assert_eq!(g.queue.len(), 1);
        assert_eq!(i32::from_le_bytes(g.queue[0].1[8..12].try_into().unwrap()), 8);
        let rejected = Reply::Stored { eresult: 8, crc: 15, synced: false, reverted: vec![(1, 1000)] };
        assert!(apply_store_stats_reply(&mut g, &[(21, 0)], Some(rejected)).is_empty());
        assert_eq!((g.stats.stats[0].stored, g.stats.stats[0].value), (3, 7));
        let failed = Reply::Stored { eresult: 2, crc: 999, synced: false, reverted: vec![(1, 0)] };
        assert!(apply_store_stats_reply(&mut g, &[(1, 7)], Some(failed)).is_empty());
        assert_eq!((g.stats.crc, g.stats.stats[0].stored, g.stats.stats[0].value), (15, 3, 7));
        g.queue.clear();
        g.session = None;
    }

    #[test]
    fn offline_friend_status_and_capability_boundaries_are_honest() {
        use crate::protocol::{CapabilityBoundary, Friend, InGameCapability, capability_boundary};

        let mut session = Session {
            app_id: 480,
            steam_id: 100,
            friends: vec![Friend { steam_id: 200, name: "Bob".into(), state: 1, relationship: 3, game: 730 }],
            offline: true,
            ..Default::default()
        };
        assert_eq!(friend_persona_state(&session, 100), 0);
        assert_eq!(friend_persona_state(&session, 200), 0);
        assert_eq!(friend_game_played(&session, 100), 480);
        assert_eq!(friend_game_played(&session, 200), 0);

        session.offline = false;
        assert_eq!(friend_persona_state(&session, 100), 1);
        assert_eq!(friend_persona_state(&session, 200), 1);
        assert_eq!(friend_game_played(&session, 200), 730);

        assert_eq!(capability_boundary(InGameCapability::AchievementsAndStatsSync, false), CapabilityBoundary::LocalOnly);
        assert_eq!(capability_boundary(InGameCapability::AchievementsAndStatsSync, true), CapabilityBoundary::AuroraDirect);
        assert_eq!(capability_boundary(InGameCapability::DlcOwnership, false), CapabilityBoundary::LocalOnly);
        assert_eq!(capability_boundary(InGameCapability::DlcOwnership, true), CapabilityBoundary::AuroraDirect);
        assert_eq!(capability_boundary(InGameCapability::InventoryPurchaseCheckout, true), CapabilityBoundary::OfficialClientRequired);
        assert_eq!(capability_boundary(InGameCapability::InventoryCrossUserSignatureVerify, true), CapabilityBoundary::OfficialClientRequired);
        assert_eq!(capability_boundary(InGameCapability::ScreenshotCloudUpload, true), CapabilityBoundary::OfficialClientRequired);
        assert_eq!(capability_boundary(InGameCapability::GameServerOtherPlayerStats, true), CapabilityBoundary::OfficialClientRequired);
    }

    #[test]
    fn wine_path_translates_posix_to_z_drive_and_normalizes_separators() {
        assert_eq!(
            translate_wine_path("/var/home/armada/.local/share/Steam/steamapps/common/TUNIC"),
            r"Z:\var\home\armada\.local\share\Steam\steamapps\common\TUNIC"
        );
        assert_eq!(translate_wine_path("/"), r"Z:\");
        assert_eq!(translate_wine_path("///tmp/aurora"), r"Z:\tmp\aurora");
        assert_eq!(translate_wine_path("Z:/var/home/armada/Steam"), r"Z:\var\home\armada\Steam");
        assert_eq!(translate_wine_path(r"C:\Program Files (x86)\Steam"), r"C:\Program Files (x86)\Steam");
        assert_eq!(translate_wine_path("relative/save.dat"), "relative/save.dat");
    }
}
