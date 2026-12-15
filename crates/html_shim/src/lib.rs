//! Linux `LD_PRELOAD` shim for games that call `ISteamHTMLSurface::CreateBrowser`
//! while running under Aurora's headless `steamhost` (which runs Valve's
//! `steamclient.so` without `steamui.so` or `steamwebhelper`).
//!
//! Without `steamwebhelper`, `ISteamHTMLSurface::CreateBrowser()` returns a
//! `SteamAPICall_t` that never completes (`HTML_BrowserReady_t`, callback 4501),
//! causing games such as Microsoft Flight Simulator (2020) to hang indefinitely
//! on their boot splash screen.
//!
//! This shim intercepts only `steamclient.so`'s `CreateInterface` and callback
//! exports via `dlsym`, wraps `ISteamClient` (`SteamClient016`..`023`) to
//! return a headless `ISteamHTMLSurface` implementation whose `Init()` returns
//! `true` and whose `CreateBrowser()` immediately completes with a synthetic
//! `HTML_BrowserReady_t` handle. All other interfaces and callbacks are
//! forwarded untouched to Valve's `steamclient.so`.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

static LOG_PATH: OnceLock<Option<String>> = OnceLock::new();

fn trace_log(msg: std::fmt::Arguments<'_>) {
    let path = LOG_PATH.get_or_init(|| {
        std::env::var("AURORA_HTML_SHIM_LOG").ok().filter(|s| !s.is_empty())
    });
    let Some(path) = path else { return };
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[pid={}] {}", std::process::id(), msg);
    }
}

// Match the helper's non-empty LOAD requirement before starting a process.
// Never turn a conversion diagnostic into a navigation target.
fn load_target(url: &CStr) -> Option<&str> {
    let target = url.to_str().ok()?.trim();
    (!target.is_empty()).then_some(target)
}

const K_I_STEAM_API_CALL_COMPLETED: i32 = 703;
const K_I_HTML_BROWSER_READY: i32 = 4501;
const K_I_HTML_CLOSE_BROWSER: i32 = 4504;
const K_I_HTML_URL_CHANGED: i32 = 4505;
const K_I_HTML_FINISHED_REQUEST: i32 = 4506;
const K_I_HTML_START_REQUEST: i32 = 4513;

/// Synthetic `SteamAPICall_t` range unlikely to collide with Valve's sequential IDs.
const FAKE_CALL_BASE: u64 = 0x7A7A_0000_0000_0001;
const MAX_COMPLETED: usize = 64;

static EMPTY_CSTR: &CStr = c"";

#[repr(C)]
struct CallbackMsg {
    h_steam_user: i32,
    i_callback: i32,
    pub_param: *mut u8,
    cub_param: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SteamApiCallCompleted {
    h_async_call: u64,
    i_callback: i32,
    cub_param: u32,
}

// Valve's Linux x86_64 Steamworks SDK uses `#pragma pack(push, 4)` for callback
// structs (verified against Proton's `lsteamclient.so` u64->w64 converters).
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct HtmlCloseBrowser {
    un_browser_handle: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct HtmlStartRequest {
    un_browser_handle: u32,
    pch_url: *const c_char,
    pch_target: *const c_char,
    pch_post_data: *const c_char,
    b_is_redirect: u8,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct HtmlUrlChanged {
    un_browser_handle: u32,
    pch_url: *const c_char,
    pch_post_data: *const c_char,
    b_is_redirect: u8,
    pch_page_title: *const c_char,
    b_new_navigation: u8,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct HtmlFinishedRequest {
    un_browser_handle: u32,
    pch_url: *const c_char,
    pch_page_title: *const c_char,
}

enum QueuedCallback {
    ApiCallCompleted(SteamApiCallCompleted),
    StartRequest { handle: u32, url: CString, is_redirect: bool },
    UrlChanged { handle: u32, url: CString, is_redirect: bool },
    FinishedRequest { handle: u32, url: CString },
    CloseBrowser { handle: u32 },
}

#[allow(dead_code)]
struct DeliveringCallback {
    pipe: i32,
    /// Kept alive until `Steam_FreeLastCallback` so `pch_url` pointers remain valid.
    _url: Option<CString>,
}

struct View {
    size: (u32, u32),
    source: Option<Arc<()>>,
}

impl View {
    fn new() -> Self {
        Self { size: (700, 720), source: None }
    }

    fn resize(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 {
            return None;
        }
        self.size = (w.clamp(320, 3840), h.clamp(240, 2160));
        Some(self.size)
    }
}

#[derive(Default)]
struct ShimState {
    views: BTreeMap<u32, View>,
    pending: VecDeque<QueuedCallback>,
    completed: VecDeque<(u64, u32)>,
    delivering: Option<DeliveringCallback>,
}

static STATE: Mutex<ShimState> = Mutex::new(ShimState {
    views: BTreeMap::new(),
    pending: VecDeque::new(),
    completed: VecDeque::new(),
    delivering: None,
});
static NEXT_CALL: AtomicU64 = AtomicU64::new(FAKE_CALL_BASE);
static NEXT_HANDLE: AtomicU32 = AtomicU32::new(1);

fn is_fake_call(call: u64) -> bool {
    call >= FAKE_CALL_BASE && call < FAKE_CALL_BASE.saturating_add(0x1000_0000)
}

fn enqueue_browser_ready() -> u64 {
    let call = NEXT_CALL.fetch_add(1, Ordering::Relaxed);
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed).max(1);
    if let Ok(mut st) = STATE.lock() {
        st.queue_ready(call, handle);
    }
    call
}

impl ShimState {
    fn queue_ready(&mut self, call: u64, handle: u32) {
        if self.completed.len() >= MAX_COMPLETED {
            if let Some((expired, _)) = self.completed.pop_front() {
                // Never advertise a BrowserReady result we can no longer return.
                self.remove_ready_notice(expired);
            }
        }
        self.completed.push_back((call, handle));
        self.pending.push_back(QueuedCallback::ApiCallCompleted(SteamApiCallCompleted {
            h_async_call: call,
            i_callback: K_I_HTML_BROWSER_READY,
            cub_param: 4,
        }));
    }

    fn remove_ready_notice(&mut self, call: u64) {
        self.pending.retain(|ev| {
            !matches!(ev, QueuedCallback::ApiCallCompleted(c) if c.h_async_call == call)
        });
    }

    fn take_ready(&mut self, call: u64) -> Option<u32> {
        let pos = self.completed.iter().position(|(c, _)| *c == call)?;
        let handle = self.completed.remove(pos)?.1;
        // Polling can consume this call before the next callback pump.
        self.remove_ready_notice(call);
        self.views.insert(handle, View::new());
        Some(handle)
    }

    fn discard_pending(&mut self, id: u32) {
        self.pending.retain(|ev| match ev {
            QueuedCallback::ApiCallCompleted(_) => true,
            QueuedCallback::StartRequest { handle, .. }
            | QueuedCallback::UrlChanged { handle, .. }
            | QueuedCallback::FinishedRequest { handle, .. }
            | QueuedCallback::CloseBrowser { handle } => *handle != id,
        });
    }

    fn begin_load(&mut self, id: u32, owner: &Arc<()>) -> Option<(u32, u32)> {
        let view = self.views.get_mut(&id)?;
        let size = view.size;
        view.source = Some(owner.clone());
        self.discard_pending(id);
        Some(size)
    }

    fn owns(&self, id: u32, owner: &Arc<()>) -> bool {
        self.views.get(&id).and_then(|v| v.source.as_ref()).is_some_and(|current| Arc::ptr_eq(current, owner))
    }

    fn publish(&mut self, id: u32, owner: &Arc<()>, ev: QueuedCallback) {
        if !self.owns(id, owner) {
            return;
        }
        if matches!(ev, QueuedCallback::CloseBrowser { .. }) {
            if let Some(view) = self.views.get_mut(&id) {
                view.source = None;
            }
        }
        self.pending.push_back(ev);
    }
}

fn publish(handle: u32, owner: &Arc<()>, ev: QueuedCallback) {
    if let Ok(mut st) = STATE.lock() {
        st.publish(handle, owner, ev);
    }
}

static mut DELIVERING_API_CALL: SteamApiCallCompleted = SteamApiCallCompleted {
    h_async_call: 0,
    i_callback: 0,
    cub_param: 0,
};
static mut DELIVERING_CLOSE: HtmlCloseBrowser = HtmlCloseBrowser { un_browser_handle: 0 };
static mut DELIVERING_START: HtmlStartRequest = HtmlStartRequest {
    un_browser_handle: 0,
    pch_url: std::ptr::null(),
    pch_target: std::ptr::null(),
    pch_post_data: std::ptr::null(),
    b_is_redirect: 0,
};
static mut DELIVERING_URL: HtmlUrlChanged = HtmlUrlChanged {
    un_browser_handle: 0,
    pch_url: std::ptr::null(),
    pch_post_data: std::ptr::null(),
    b_is_redirect: 0,
    pch_page_title: std::ptr::null(),
    b_new_navigation: 0,
};
static mut DELIVERING_FINISHED: HtmlFinishedRequest = HtmlFinishedRequest {
    un_browser_handle: 0,
    pch_url: std::ptr::null(),
    pch_page_title: std::ptr::null(),
};

fn pop_next_callback(pipe: i32) -> Option<(i32, *mut u8, i32)> {
    let mut st = STATE.lock().ok()?;
    if st.delivering.is_some() {
        return None;
    }
    let ev = st.pending.pop_front()?;
    // SAFETY: static DELIVERING_* buffers are only mutated while `st.delivering`
    // is None and remain untouched until `Steam_FreeLastCallback` clears it.
    match ev {
        QueuedCallback::ApiCallCompleted(payload) => {
            st.delivering = Some(DeliveringCallback { pipe, _url: None });
            unsafe {
                DELIVERING_API_CALL = payload;
                Some((
                    K_I_STEAM_API_CALL_COMPLETED,
                    (&raw mut DELIVERING_API_CALL).cast::<u8>(),
                    size_of::<SteamApiCallCompleted>() as i32,
                ))
            }
        }
        QueuedCallback::StartRequest { handle, url, is_redirect } => {
            let url_ptr = url.as_ptr();
            st.delivering = Some(DeliveringCallback { pipe, _url: Some(url) });
            unsafe {
                DELIVERING_START = HtmlStartRequest {
                    un_browser_handle: handle,
                    pch_url: url_ptr,
                    pch_target: EMPTY_CSTR.as_ptr(),
                    pch_post_data: EMPTY_CSTR.as_ptr(),
                    b_is_redirect: u8::from(is_redirect),
                };
                Some((
                    K_I_HTML_START_REQUEST,
                    (&raw mut DELIVERING_START).cast::<u8>(),
                    size_of::<HtmlStartRequest>() as i32,
                ))
            }
        }
        QueuedCallback::UrlChanged { handle, url, is_redirect } => {
            let url_ptr = url.as_ptr();
            st.delivering = Some(DeliveringCallback { pipe, _url: Some(url) });
            unsafe {
                DELIVERING_URL = HtmlUrlChanged {
                    un_browser_handle: handle,
                    pch_url: url_ptr,
                    pch_post_data: EMPTY_CSTR.as_ptr(),
                    b_is_redirect: u8::from(is_redirect),
                    pch_page_title: EMPTY_CSTR.as_ptr(),
                    b_new_navigation: 1,
                };
                Some((
                    K_I_HTML_URL_CHANGED,
                    (&raw mut DELIVERING_URL).cast::<u8>(),
                    size_of::<HtmlUrlChanged>() as i32,
                ))
            }
        }
        QueuedCallback::FinishedRequest { handle, url } => {
            let url_ptr = url.as_ptr();
            st.delivering = Some(DeliveringCallback { pipe, _url: Some(url) });
            unsafe {
                DELIVERING_FINISHED = HtmlFinishedRequest {
                    un_browser_handle: handle,
                    pch_url: url_ptr,
                    pch_page_title: EMPTY_CSTR.as_ptr(),
                };
                Some((
                    K_I_HTML_FINISHED_REQUEST,
                    (&raw mut DELIVERING_FINISHED).cast::<u8>(),
                    size_of::<HtmlFinishedRequest>() as i32,
                ))
            }
        }
        QueuedCallback::CloseBrowser { handle } => {
            st.delivering = Some(DeliveringCallback { pipe, _url: None });
            unsafe {
                DELIVERING_CLOSE = HtmlCloseBrowser { un_browser_handle: handle };
                Some((
                    K_I_HTML_CLOSE_BROWSER,
                    (&raw mut DELIVERING_CLOSE).cast::<u8>(),
                    size_of::<HtmlCloseBrowser>() as i32,
                ))
            }
        }
    }
}

fn finish_delivering(pipe: i32) -> bool {
    let Ok(mut st) = STATE.lock() else { return false };
    st.release_callback(pipe)
}

impl ShimState {
    fn release_callback(&mut self, pipe: i32) -> bool {
        // Another pipe can receive a real callback during a synthetic borrow.
        // Its FreeLastCallback must reach Steam without dropping our URL.
        self.delivering.take_if(|cb| cb.pipe == pipe).is_some()
    }
}

fn take_api_call_result(call: u64) -> Option<u32> {
    STATE.lock().ok()?.take_ready(call)
}

fn has_api_call_result(call: u64) -> bool {
    STATE.lock().ok().is_some_and(|st| st.completed.iter().any(|(c, _)| *c == call))
}

// ------------------------------------------------ On-demand webview helper

struct HelperProc<W = Arc<Mutex<ChildStdin>>> {
    owner: Arc<()>,
    stdin: W,
    last_size: (u32, u32),
}

// RemoveBrowser may already have retired this pipe and a later LoadURL
// may have opened another one under the same handle.
fn retire_helper<W>(map: &mut HashMap<u32, HelperProc<W>>, handle: u32, owner: &Arc<()>) -> bool {
    if map.get(&handle).is_some_and(|p| Arc::ptr_eq(&p.owner, owner)) {
        map.remove(&handle);
        return true;
    }
    false
}

static HELPERS: OnceLock<Mutex<HashMap<u32, HelperProc>>> = OnceLock::new();

fn helpers() -> &'static Mutex<HashMap<u32, HelperProc>> {
    HELPERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn find_helper_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AURORA_HTML_HELPER").filter(|s| !s.is_empty()).map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(dir) = interpose::self_lib_dir() {
        let candidate = dir.join("aurora-html-helper");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    Some(PathBuf::from("aurora-html-helper"))
}

// The reply body can include private navigation data. Even malformed replies
// must not be echoed to a persistent trace.
fn trace_kind(line: &str) -> &'static str {
    match line.split_once(' ').map_or(line, |(kind, _)| kind) {
        "START" => "START",
        "URL" => "URL",
        "FINISHED" => "FINISHED",
        "ERROR" => "ERROR",
        "READY" => "READY",
        "CLOSED" => "CLOSED",
        _ => "UNKNOWN",
    }
}

fn failure_hint(line: &str) -> Option<&'static str> {
    match line {
        "ERROR STARTUP" => Some("Web helper exited before startup. Check the runtime package."),
        "ERROR PIPE" => Some("The web helper connection closed. Reopen the web view to retry."),
        "ERROR SPAWN" => Some("Cannot start aurora-html-helper. Check the application package."),
        "ERROR WEBKIT" => Some("Web view unavailable. Check GTK 3 and WebKitGTK 4.1 or 4.0."),
        "ERROR DISPLAY" => Some("Web view unavailable. GTK could not connect to the display."),
        "ERROR INPUT" => Some("Web view unavailable. Cannot start the command reader."),
        "ERROR RENDERER" => Some("The web process stopped. Reopen the web view to retry."),
        "ERROR WINDOW" => Some("Web view unavailable. Could not create the window."),
        _ => None,
    }
}

fn report_failure(hint: Option<&str>) {
    if let Some(hint) = hint {
        let _ = writeln!(std::io::stderr(), "Aurora: {hint}");
    }
}

// A process can die halfway through FINISHED. A trailing fragment is not
// an event: all helper replies, including CLOSED, are newline terminated.
fn next_reply<'a>(reader: &mut impl BufRead, buf: &'a mut String) -> Option<&'a str> {
    buf.clear();
    reader.read_line(buf).ok()?;
    buf.strip_suffix('\n').map(|line| line.trim_end_matches('\r'))
}

fn navigation_reply(handle: u32, line: &str) -> Option<QueuedCallback> {
    let (kind, payload) = line.split_once(' ')?;
    let url = |s: &str| CString::new(s).ok().filter(|s| !s.as_bytes().is_empty());
    match kind {
        "FINISHED" => Some(QueuedCallback::FinishedRequest { handle, url: url(payload)? }),
        "START" | "URL" => {
            let (redirect, value) = payload.split_once(' ')?;
            let is_redirect = match redirect {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            let url = url(value)?;
            Some(if kind == "START" {
                QueuedCallback::StartRequest { handle, url, is_redirect }
            } else {
                QueuedCallback::UrlChanged { handle, url, is_redirect }
            })
        }
        _ => None,
    }
}

fn spawn_helper_for(handle: u32, initial_size: (u32, u32), owner: Arc<()>) -> Option<HelperProc> {
    let bin = find_helper_binary()?;
    trace_log(format_args!("spawning helper for handle={handle}"));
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
    // Start the reader first: thread exhaustion must fail the request before
    // creating a child. Only the pipe is transferred to the caller.
    let (started, ready) = std::sync::mpsc::sync_channel(1);
    let reader_owner = owner.clone();
    std::thread::Builder::new().name("html-reader".into()).spawn(move || {
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                trace_log(format_args!("helper spawn failed: {}", e));
                return;
            }
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            drop(started);
            let _ = child.wait();
            return;
        };
        if started.send(stdin).is_err() {
            drop(stdout);
            let _ = child.wait();
            return;
        }
        drop(started);
        // A launcher may start but fail before exec'ing the actual helper.
        // Keep only constant hints, never untrusted process output.
        let mut failure = failure_hint("ERROR STARTUP");
        let mut reader = BufReader::new(stdout);
        let mut buf = String::new();
        while let Some(line) = next_reply(&mut reader, &mut buf) {
            trace_log(format_args!("helper[{handle}] -> {}", trace_kind(line)));
            if let Some(event) = navigation_reply(handle, line) {
                publish(handle, &reader_owner, event);
            } else if line == "READY" {
                failure = None;
            } else if line.starts_with("ERROR ") {
                failure = failure_hint(line).or(failure);
            } else if line == "CLOSED" {
                break;
            }
        }
        // CLOSED, EOF and read failure end the same session. Drop its input
        // before waiting so a helper waiting on stdin can also terminate.
        if let Ok(mut map) = helpers().lock() {
            if retire_helper(&mut map, handle, &reader_owner) {
                publish(handle, &reader_owner, QueuedCallback::CloseBrowser { handle });
                drop(map);
                report_failure(failure);
            }
        }
        let _ = child.wait();
    }).ok()?;

    let stdin = ready.recv().ok()?;
    Some(HelperProc { owner, stdin: Arc::new(Mutex::new(stdin)), last_size: initial_size })
}

fn send_line(writer: &mut impl Write, msg: std::fmt::Arguments<'_>) -> bool {
    writeln!(writer, "{msg}").and_then(|_| writer.flush()).is_ok()
}

// A slow helper must not prevent another reader from retiring its window.
// Never wait for a pipe while holding HELPERS or STATE.
enum CommandLine<'a> {
    Load(&'a str),
    Size(u32, u32),
}

impl CommandLine<'_> {
    // Another writer may have finished a newer resize while we waited for stdin.
    fn current(&self, st: &ShimState, handle: u32, owner: &Arc<()>) -> bool {
        st.owns(handle, owner)
            && match *self {
                Self::Load(_) => true,
                Self::Size(w, h) => st.views.get(&handle).is_some_and(|v| v.size == (w, h)),
            }
    }
}

fn send_helper(
    handle: u32,
    map: std::sync::MutexGuard<'_, HashMap<u32, HelperProc>>,
    msg: CommandLine<'_>,
) {
    let Some(proc) = map.get(&handle) else { return };
    let (owner, input) = (proc.owner.clone(), proc.stdin.clone());
    drop(map);
    if let Ok(mut writer) = input.lock() {
        if !STATE.lock().is_ok_and(|st| msg.current(&st, handle, &owner)) {
            return;
        }
        let sent = match msg {
            CommandLine::Load(url) => send_line(&mut *writer, format_args!("LOAD {url}")),
            CommandLine::Size(w, h) => send_line(&mut *writer, format_args!("SIZE {w} {h}")),
        };
        if sent {
            return;
        }
    }
    if let Ok(mut map) = helpers().lock() {
        if retire_helper(&mut map, handle, &owner) {
            publish(handle, &owner, QueuedCallback::CloseBrowser { handle });
            drop(map);
            report_failure(failure_hint("ERROR PIPE"));
        }
    }
}

fn close_pipe<W: Write>(proc: HelperProc<Arc<Mutex<W>>>) {
    // Never queue shutdown behind a blocked LOAD. After retirement any
    // remaining writer drops the final handle, which the helper sees as EOF.
    if let Ok(mut writer) = proc.stdin.try_lock() {
        send_line(&mut *writer, format_args!("CLOSE"));
    }
}

fn helper_load_url(handle: u32, url: &str) {
    let clean = url.replace(['\r', '\n'], "");
    if clean.is_empty() {
        return;
    }
    let Ok(mut map) = helpers().lock() else { return };
    if !map.contains_key(&handle) {
        let owner = Arc::new(());
        let Some(size) = STATE.lock().ok().and_then(|mut st| st.begin_load(handle, &owner)) else { return };
        if let Some(proc) = spawn_helper_for(handle, size, owner.clone()) {
            map.insert(handle, proc);
        } else {
            drop(map);
            report_failure(failure_hint("ERROR SPAWN"));
            publish(handle, &owner, QueuedCallback::CloseBrowser { handle });
            return;
        }
    }
    send_helper(handle, map, CommandLine::Load(&clean));
}

fn helper_set_size(handle: u32, w: u32, h: u32) {
    let Ok(mut map) = helpers().lock() else { return };
    let Some((w, h)) = STATE.lock().ok().and_then(|mut st| st.views.get_mut(&handle)?.resize(w, h)) else { return };
    let Some(proc) = map.get_mut(&handle) else { return };
    if proc.last_size != (w, h) {
        proc.last_size = (w, h);
        send_helper(handle, map, CommandLine::Size(w, h));
    }
}

fn helper_close(handle: u32) {
    let Ok(mut map) = helpers().lock() else { return };
    if let Ok(mut st) = STATE.lock() {
        st.views.remove(&handle);
        st.discard_pending(handle);
    }
    let removed = map.remove(&handle);
    drop(map);
    if let Some(proc) = removed {
        close_pipe(proc);
    }
}

fn helper_close_all() {
    let Ok(mut map) = helpers().lock() else { return };
    if let Ok(mut st) = STATE.lock() {
        st.views.clear();
        st.completed.clear();
        st.pending.clear();
        // Keep an already borrowed callback alive until FreeLastCallback.
    }
    let removed = std::mem::take(&mut *map);
    drop(map);
    for proc in removed.into_values() {
        close_pipe(proc);
    }
}

// ------------------------------------------------ ISteamHTMLSurface vtable

extern "C" fn html_init(_self: *mut c_void) -> u8 {
    trace_log(format_args!("ISteamHTMLSurface::Init() -> 1"));
    1
}

extern "C" fn html_shutdown(_self: *mut c_void) -> u8 {
    trace_log(format_args!("ISteamHTMLSurface::Shutdown() -> 1"));
    helper_close_all();
    1
}

extern "C" fn html_create_browser(_self: *mut c_void, _ua: *const c_char, _css: *const c_char) -> u64 {
    let call = enqueue_browser_ready();
    trace_log(format_args!("ISteamHTMLSurface::CreateBrowser -> {call:#x}"));
    call
}

extern "C" fn html_remove_browser(_self: *mut c_void, handle: u32) {
    trace_log(format_args!("ISteamHTMLSurface::RemoveBrowser(handle={})", handle));
    helper_close(handle);
}

extern "C" fn html_load_url(_self: *mut c_void, handle: u32, url: *const c_char, _post: *const c_char) {
    trace_log(format_args!("ISteamHTMLSurface::LoadURL(handle={handle})"));
    if !url.is_null() {
        if let Some(target) = load_target(unsafe { CStr::from_ptr(url) }) {
            helper_load_url(handle, target);
        }
    }
}

extern "C" fn html_set_size(_self: *mut c_void, handle: u32, w: u32, h: u32) {
    helper_set_size(handle, w, h);
}

extern "C" fn html_add_header(_self: *mut c_void, handle: u32, _key: *const c_char, _val: *const c_char) {
    trace_log(format_args!("ISteamHTMLSurface::AddHeader(handle={handle})"));
}

extern "C" fn html_exec_js(_self: *mut c_void, handle: u32, _script: *const c_char) {
    trace_log(format_args!("ISteamHTMLSurface::ExecuteJavascript(handle={handle})"));
}

extern "C" fn html_allow_start_request(_self: *mut c_void, handle: u32, allowed: u8) {
    trace_log(format_args!(
        "ISteamHTMLSurface::AllowStartRequest(handle={}, allowed={})",
        handle, allowed
    ));
}

extern "C" fn html_stub_slot<const SLOT: usize>(_self: *mut c_void) -> usize {
    trace_log(format_args!("ISteamHTMLSurface::stub(slot={})", SLOT));
    0
}

// Itanium C++ ABI: virtual destructor occupies slots 0 and 1,
// so Init=2, Shutdown=3, CreateBrowser=4, RemoveBrowser=5, LoadURL=6, SetSize=7, ...
const HTML_VT_LEN: usize = 48;

#[repr(C)]
struct HtmlVtable([*const c_void; HTML_VT_LEN]);
unsafe impl Sync for HtmlVtable {}

static HTML_VTABLE: HtmlVtable = HtmlVtable([
    html_stub_slot::<0> as *const c_void,
    html_stub_slot::<1> as *const c_void,
    html_init as *const c_void,
    html_shutdown as *const c_void,
    html_create_browser as *const c_void,
    html_remove_browser as *const c_void,
    html_load_url as *const c_void,
    html_set_size as *const c_void,
    html_stub_slot::<8> as *const c_void,
    html_stub_slot::<9> as *const c_void,
    html_stub_slot::<10> as *const c_void,
    html_stub_slot::<11> as *const c_void,
    html_add_header as *const c_void,
    html_exec_js as *const c_void,
    html_stub_slot::<14> as *const c_void,
    html_stub_slot::<15> as *const c_void,
    html_stub_slot::<16> as *const c_void,
    html_stub_slot::<17> as *const c_void,
    html_stub_slot::<18> as *const c_void,
    html_stub_slot::<19> as *const c_void,
    html_stub_slot::<20> as *const c_void,
    html_stub_slot::<21> as *const c_void,
    html_stub_slot::<22> as *const c_void,
    html_stub_slot::<23> as *const c_void,
    html_stub_slot::<24> as *const c_void,
    html_stub_slot::<25> as *const c_void,
    html_stub_slot::<26> as *const c_void,
    html_stub_slot::<27> as *const c_void,
    html_stub_slot::<28> as *const c_void,
    html_stub_slot::<29> as *const c_void,
    html_stub_slot::<30> as *const c_void,
    html_stub_slot::<31> as *const c_void,
    html_stub_slot::<32> as *const c_void,
    html_stub_slot::<33> as *const c_void,
    html_stub_slot::<34> as *const c_void,
    html_stub_slot::<35> as *const c_void,
    html_allow_start_request as *const c_void,
    html_stub_slot::<37> as *const c_void,
    html_stub_slot::<38> as *const c_void,
    html_stub_slot::<39> as *const c_void,
    html_stub_slot::<40> as *const c_void,
    html_stub_slot::<41> as *const c_void,
    html_stub_slot::<42> as *const c_void,
    html_stub_slot::<43> as *const c_void,
    html_stub_slot::<44> as *const c_void,
    html_stub_slot::<45> as *const c_void,
    html_stub_slot::<46> as *const c_void,
    html_stub_slot::<47> as *const c_void,
]);

#[repr(C)]
struct HtmlObject {
    vptr: *const *const c_void,
}
unsafe impl Sync for HtmlObject {}

static HTML_OBJ: HtmlObject = HtmlObject { vptr: HTML_VTABLE.0.as_ptr() };

// ------------------------------------------------ ISteamClient wrapper

type GetGenericFn = unsafe extern "C" fn(*mut c_void, i32, i32, *const c_char) -> *mut c_void;
type GetHtmlFn = unsafe extern "C" fn(*mut c_void, i32, i32, *const c_char) -> *mut c_void;

#[repr(C)]
struct ClientObject {
    vptr: *const *const c_void,
    real: AtomicPtr<c_void>,
}
unsafe impl Sync for ClientObject {}

#[inline]
unsafe fn real_client(wrapper: *mut c_void) -> *mut c_void {
    if wrapper.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { (*(wrapper as *const ClientObject)).real.load(Ordering::Acquire) }
}

unsafe extern "C" fn my_get_generic(
    self_: *mut c_void,
    user: i32,
    pipe: i32,
    ver: *const c_char,
) -> *mut c_void {
    if !ver.is_null() {
        if let Ok(s) = unsafe { CStr::from_ptr(ver) }.to_str() {
            if s.starts_with("STEAMHTMLSURFACE_INTERFACE_VERSION") {
                trace_log(format_args!("GetISteamGenericInterface(ver={:?}) -> HTML_OBJ", s));
                return &raw const HTML_OBJ as *mut c_void;
            }
        }
    }
    let real = unsafe { real_client(self_) };
    if real.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        let vt = *(real as *const *const *const c_void);
        let f: GetGenericFn = std::mem::transmute(*vt.add(12));
        f(real, user, pipe, ver)
    }
}

unsafe extern "C" fn my_get_html_surface<const SLOT: usize>(
    self_: *mut c_void,
    user: i32,
    pipe: i32,
    ver: *const c_char,
) -> *mut c_void {
    if !ver.is_null() {
        if let Ok(s) = unsafe { CStr::from_ptr(ver) }.to_str() {
            if s.starts_with("STEAMHTMLSURFACE_INTERFACE_VERSION") {
                trace_log(format_args!("GetISteamHTMLSurface<{}>(ver={:?}) -> HTML_OBJ", SLOT, s));
                return &raw const HTML_OBJ as *mut c_void;
            }
        }
    }
    let real = unsafe { real_client(self_) };
    if real.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        let vt = *(real as *const *const *const c_void);
        let f: GetHtmlFn = std::mem::transmute(*vt.add(SLOT));
        f(real, user, pipe, ver)
    }
}

macro_rules! client_thunk {
    ($name:ident, $slot:expr) => {
        unsafe extern "C" fn $name(
            self_: *mut c_void,
            a: usize,
            b: usize,
            c: usize,
            d: usize,
            e: usize,
        ) -> usize {
            let real = unsafe { real_client(self_) };
            if real.is_null() {
                return 0;
            }
            type Fn5 = unsafe extern "C" fn(*mut c_void, usize, usize, usize, usize, usize) -> usize;
            unsafe {
                let vt = *(real as *const *const *const c_void);
                let f: Fn5 = std::mem::transmute(*vt.add($slot));
                f(real, a, b, c, d, e)
            }
        }
    };
}

client_thunk!(ct_0, 0);
client_thunk!(ct_1, 1);
client_thunk!(ct_2, 2);
client_thunk!(ct_3, 3);
client_thunk!(ct_4, 4);
client_thunk!(ct_5, 5);
client_thunk!(ct_6, 6);
client_thunk!(ct_7, 7);
client_thunk!(ct_8, 8);
client_thunk!(ct_9, 9);
client_thunk!(ct_10, 10);
client_thunk!(ct_11, 11);
client_thunk!(ct_13, 13);
client_thunk!(ct_14, 14);
client_thunk!(ct_15, 15);
client_thunk!(ct_16, 16);
client_thunk!(ct_17, 17);
client_thunk!(ct_18, 18);
client_thunk!(ct_19, 19);
client_thunk!(ct_20, 20);
client_thunk!(ct_21, 21);
client_thunk!(ct_22, 22);
client_thunk!(ct_23, 23);
client_thunk!(ct_24, 24);
client_thunk!(ct_25, 25);
client_thunk!(ct_26, 26);
client_thunk!(ct_27, 27);
client_thunk!(ct_28, 28);
client_thunk!(ct_29, 29);
client_thunk!(ct_30, 30);
client_thunk!(ct_31, 31);
client_thunk!(ct_32, 32);
client_thunk!(ct_33, 33);
client_thunk!(ct_34, 34);
client_thunk!(ct_35, 35);
client_thunk!(ct_36, 36);
client_thunk!(ct_37, 37);
client_thunk!(ct_38, 38);
client_thunk!(ct_39, 39);
client_thunk!(ct_40, 40);
client_thunk!(ct_41, 41);
client_thunk!(ct_42, 42);
client_thunk!(ct_43, 43);

#[repr(C)]
struct ClientVtable([*const c_void; 44]);
unsafe impl Sync for ClientVtable {}

const fn base_client_vtable() -> [*const c_void; 44] {
    [
        ct_0 as *const c_void,
        ct_1 as *const c_void,
        ct_2 as *const c_void,
        ct_3 as *const c_void,
        ct_4 as *const c_void,
        ct_5 as *const c_void,
        ct_6 as *const c_void,
        ct_7 as *const c_void,
        ct_8 as *const c_void,
        ct_9 as *const c_void,
        ct_10 as *const c_void,
        ct_11 as *const c_void,
        my_get_generic as *const c_void,
        ct_13 as *const c_void,
        ct_14 as *const c_void,
        ct_15 as *const c_void,
        ct_16 as *const c_void,
        ct_17 as *const c_void,
        ct_18 as *const c_void,
        ct_19 as *const c_void,
        ct_20 as *const c_void,
        ct_21 as *const c_void,
        ct_22 as *const c_void,
        ct_23 as *const c_void,
        ct_24 as *const c_void,
        ct_25 as *const c_void,
        ct_26 as *const c_void,
        ct_27 as *const c_void,
        ct_28 as *const c_void,
        ct_29 as *const c_void,
        ct_30 as *const c_void,
        ct_31 as *const c_void,
        ct_32 as *const c_void,
        ct_33 as *const c_void,
        ct_34 as *const c_void,
        ct_35 as *const c_void,
        ct_36 as *const c_void,
        ct_37 as *const c_void,
        ct_38 as *const c_void,
        ct_39 as *const c_void,
        ct_40 as *const c_void,
        ct_41 as *const c_void,
        ct_42 as *const c_void,
        ct_43 as *const c_void,
    ]
}

const fn client_vtable_with_html_slot<const SLOT: usize>() -> ClientVtable {
    let mut vt = base_client_vtable();
    vt[SLOT] = my_get_html_surface::<SLOT> as *const c_void;
    ClientVtable(vt)
}

// GetISteamHTMLSurface slot indices on Linux x86_64 (verified against Proton's lsteamclient.so):
// - SteamClient016, SteamClient017: slot 30 (0xf0)
// - SteamClient018, SteamClient019, SteamClient020: slot 31 (0xf8)
// - SteamClient021: slot 29 (0xe8)
// - SteamClient023: slot 27 (0xd8)
static CLIENT_VT_HTML_30: ClientVtable = client_vtable_with_html_slot::<30>();
static CLIENT_VT_HTML_31: ClientVtable = client_vtable_with_html_slot::<31>();
static CLIENT_VT_HTML_29: ClientVtable = client_vtable_with_html_slot::<29>();
static CLIENT_VT_HTML_27: ClientVtable = client_vtable_with_html_slot::<27>();

// Per-version wrapper instances so requesting SteamClient017 (e.g. from lsteamclient.so)
// and SteamClient020 (e.g. from the game's steam_api64.dll) in the same process never
// overwrite each other's real interface pointer or vtable layout.
static CLIENT_016: ClientObject = ClientObject { vptr: CLIENT_VT_HTML_30.0.as_ptr(), real: AtomicPtr::new(std::ptr::null_mut()) };
static CLIENT_017: ClientObject = ClientObject { vptr: CLIENT_VT_HTML_30.0.as_ptr(), real: AtomicPtr::new(std::ptr::null_mut()) };
static CLIENT_018: ClientObject = ClientObject { vptr: CLIENT_VT_HTML_31.0.as_ptr(), real: AtomicPtr::new(std::ptr::null_mut()) };
static CLIENT_019: ClientObject = ClientObject { vptr: CLIENT_VT_HTML_31.0.as_ptr(), real: AtomicPtr::new(std::ptr::null_mut()) };
static CLIENT_020: ClientObject = ClientObject { vptr: CLIENT_VT_HTML_31.0.as_ptr(), real: AtomicPtr::new(std::ptr::null_mut()) };
static CLIENT_021: ClientObject = ClientObject { vptr: CLIENT_VT_HTML_29.0.as_ptr(), real: AtomicPtr::new(std::ptr::null_mut()) };
static CLIENT_023: ClientObject = ClientObject { vptr: CLIENT_VT_HTML_27.0.as_ptr(), real: AtomicPtr::new(std::ptr::null_mut()) };

fn client_wrapper_for_version(name: &str) -> Option<&'static ClientObject> {
    match name {
        "SteamClient016" => Some(&CLIENT_016),
        "SteamClient017" => Some(&CLIENT_017),
        "SteamClient018" => Some(&CLIENT_018),
        "SteamClient019" => Some(&CLIENT_019),
        "SteamClient020" => Some(&CLIENT_020),
        "SteamClient021" => Some(&CLIENT_021),
        "SteamClient023" => Some(&CLIENT_023),
        _ => None,
    }
}

// ------------------------------------------------ steamclient.so hooks

type CreateInterfaceFn = unsafe extern "C" fn(*const c_char, *mut c_int) -> *mut c_void;
type BGetCallbackFn = unsafe extern "C" fn(i32, *mut CallbackMsg) -> u8;
type FreeLastCallbackFn = unsafe extern "C" fn(i32);
type GetApiCallResultFn = unsafe extern "C" fn(i32, u64, *mut c_void, c_int, c_int, *mut u8) -> u8;
type IsApiCallCompletedFn = unsafe extern "C" fn(i32, u64, *mut u8) -> u8;

static REAL_CREATE_IFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_BGET_CB: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_FREE_CB: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_GET_API_RES: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_IS_API_DONE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

#[cfg(test)]
fn should_wrap_steamclient_version(name: &str) -> bool {
    client_wrapper_for_version(name).is_some()
}

unsafe extern "C" fn my_create_interface(name: *const c_char, rc: *mut c_int) -> *mut c_void {
    let real = REAL_CREATE_IFACE.load(Ordering::Acquire);
    if real.is_null() {
        return std::ptr::null_mut();
    }
    let f: CreateInterfaceFn = unsafe { std::mem::transmute(real) };
    let res = unsafe { f(name, rc) };
    if res.is_null() || name.is_null() {
        return res;
    }
    if let Ok(s) = unsafe { CStr::from_ptr(name) }.to_str() {
        if let Some(wrapper) = client_wrapper_for_version(s) {
            trace_log(format_args!("CreateInterface({:?}) -> wrapped (real={:?})", s, res));
            wrapper.real.store(res, Ordering::Release);
            return (wrapper as *const ClientObject).cast_mut().cast::<c_void>();
        }
    }
    res
}

unsafe extern "C" fn my_bget_callback(pipe: i32, msg: *mut CallbackMsg) -> u8 {
    if !msg.is_null() {
        if let Some((cb_id, ptr, len)) = pop_next_callback(pipe) {
            trace_log(format_args!("Steam_BGetCallback(pipe={}) -> synthetic cb={} len={}", pipe, cb_id, len));
            unsafe {
                (*msg).h_steam_user = 1;
                (*msg).i_callback = cb_id;
                (*msg).pub_param = ptr;
                (*msg).cub_param = len;
            }
            return 1;
        }
    }
    let real = REAL_BGET_CB.load(Ordering::Acquire);
    if real.is_null() {
        return 0;
    }
    let f: BGetCallbackFn = unsafe { std::mem::transmute(real) };
    unsafe { f(pipe, msg) }
}

unsafe extern "C" fn my_free_last_callback(pipe: i32) {
    if finish_delivering(pipe) {
        return;
    }
    let real = REAL_FREE_CB.load(Ordering::Acquire);
    if real.is_null() {
        return;
    }
    let f: FreeLastCallbackFn = unsafe { std::mem::transmute(real) };
    unsafe { f(pipe) }
}

unsafe extern "C" fn my_get_api_call_result(
    pipe: i32,
    call: u64,
    buf: *mut c_void,
    cub: c_int,
    expected: c_int,
    failed: *mut u8,
) -> u8 {
    if is_fake_call(call) {
        // A caller probing the buffer size may retry with a valid destination.
        if expected == K_I_HTML_BROWSER_READY && !buf.is_null() && cub >= 4 {
            if let Some(handle) = take_api_call_result(call) {
                trace_log(format_args!("Steam_GetAPICallResult(call={:#x}, expected={}) -> handle={}", call, expected, handle));
                unsafe {
                    std::ptr::copy_nonoverlapping(handle.to_le_bytes().as_ptr(), buf.cast::<u8>(), 4);
                }
                if !failed.is_null() {
                    unsafe { *failed = 0 };
                }
                return 1;
            }
        }
        trace_log(format_args!("Steam_GetAPICallResult(call={:#x}, expected={}) -> FAILED", call, expected));
        if !failed.is_null() {
            unsafe { *failed = 1 };
        }
        return 0;
    }
    let real = REAL_GET_API_RES.load(Ordering::Acquire);
    if real.is_null() {
        return 0;
    }
    let f: GetApiCallResultFn = unsafe { std::mem::transmute(real) };
    unsafe { f(pipe, call, buf, cub, expected, failed) }
}

unsafe extern "C" fn my_is_api_call_completed(pipe: i32, call: u64, failed: *mut u8) -> u8 {
    if is_fake_call(call) {
        let done = has_api_call_result(call);
        if !failed.is_null() {
            unsafe { *failed = 0 };
        }
        return u8::from(done);
    }
    let real = REAL_IS_API_DONE.load(Ordering::Acquire);
    if real.is_null() {
        return 0;
    }
    let f: IsApiCallCompletedFn = unsafe { std::mem::transmute(real) };
    unsafe { f(pipe, call, failed) }
}

// ------------------------------------------------ Linux dlsym interposer

#[cfg(target_os = "linux")]
mod interpose {
    use super::*;

    const RTLD_NEXT: *mut c_void = -1isize as *mut c_void;

    #[repr(C)]
    struct DlInfo {
        dli_fname: *const c_char,
        dli_fbase: *mut c_void,
        dli_sname: *const c_char,
        dli_saddr: *mut c_void,
    }

    unsafe extern "C" {
        fn dlvsym(handle: *mut c_void, symbol: *const c_char, version: *const c_char) -> *mut c_void;
        fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
    }

    pub(super) fn self_lib_dir() -> Option<PathBuf> {
        let mut info = DlInfo {
            dli_fname: std::ptr::null(),
            dli_fbase: std::ptr::null_mut(),
            dli_sname: std::ptr::null(),
            dli_saddr: std::ptr::null_mut(),
        };
        if unsafe { dladdr(html_init as *const c_void, &mut info) } == 0 || info.dli_fname.is_null() {
            return None;
        }
        let path = unsafe { CStr::from_ptr(info.dli_fname) }.to_str().ok()?;
        PathBuf::from(path).parent().map(PathBuf::from)
    }

    fn is_from_steamclient_so(addr: *const c_void) -> bool {
        let mut info = DlInfo {
            dli_fname: std::ptr::null(),
            dli_fbase: std::ptr::null_mut(),
            dli_sname: std::ptr::null(),
            dli_saddr: std::ptr::null_mut(),
        };
        if unsafe { dladdr(addr, &mut info) } == 0 || info.dli_fname.is_null() {
            return false;
        }
        let Ok(path) = unsafe { CStr::from_ptr(info.dli_fname) }.to_str() else {
            return false;
        };
        path.ends_with("/steamclient.so") || path == "steamclient.so"
    }

    type DlsymFn = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    static REAL_DLSYM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    fn real_dlsym() -> Option<DlsymFn> {
        let mut p = REAL_DLSYM.load(Ordering::Acquire);
        if p.is_null() {
            // Try GLIBC_2.2.5 (x86_64) and GLIBC_2.17 (aarch64) before giving up.
            for ver in [c"GLIBC_2.2.5", c"GLIBC_2.17", c"GLIBC_2.34"] {
                p = unsafe { dlvsym(RTLD_NEXT, c"dlsym".as_ptr(), ver.as_ptr()) };
                if !p.is_null() {
                    REAL_DLSYM.store(p, Ordering::Release);
                    break;
                }
            }
        }
        if p.is_null() { None } else { Some(unsafe { std::mem::transmute(p) }) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void {
        let Some(next) = real_dlsym() else {
            return std::ptr::null_mut();
        };
        let res = unsafe { next(handle, symbol) };
        if res.is_null() || symbol.is_null() {
            return res;
        }
        let Ok(name) = unsafe { CStr::from_ptr(symbol) }.to_str() else {
            return res;
        };
        match name {
            "CreateInterface" if is_from_steamclient_so(res) => {
                REAL_CREATE_IFACE.store(res, Ordering::Release);
                my_create_interface as *mut c_void
            }
            "Steam_BGetCallback" if is_from_steamclient_so(res) => {
                REAL_BGET_CB.store(res, Ordering::Release);
                my_bget_callback as *mut c_void
            }
            "Steam_FreeLastCallback" if is_from_steamclient_so(res) => {
                REAL_FREE_CB.store(res, Ordering::Release);
                my_free_last_callback as *mut c_void
            }
            "Steam_GetAPICallResult" if is_from_steamclient_so(res) => {
                REAL_GET_API_RES.store(res, Ordering::Release);
                my_get_api_call_result as *mut c_void
            }
            "Steam_IsAPICallCompleted" if is_from_steamclient_so(res) => {
                REAL_IS_API_DONE.store(res, Ordering::Release);
                my_is_api_call_completed as *mut c_void
            }
            _ => res,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_exit_releases_only_its_own_pipe_once() {
        let old = Arc::new(());
        let current = Arc::new(());
        let pipe = Arc::new(());
        let mut map = HashMap::new();
        map.insert(7, HelperProc { owner: current.clone(), stdin: pipe.clone(), last_size: (1, 1) });
        assert!(!retire_helper(&mut map, 7, &old));
        assert_eq!(Arc::strong_count(&pipe), 2);
        assert!(retire_helper(&mut map, 7, &current));
        assert_eq!(Arc::strong_count(&pipe), 1);
        assert!(!retire_helper(&mut map, 7, &current));
    }

    #[test]
    fn helper_size_before_load_is_per_view() {
        let mut a = View::new();
        let mut b = View::new();
        a.resize(1920, 1080);
        b.resize(u32::MAX, 1);
        assert_eq!(a.resize(0, 1), None);
        assert_eq!(a.size, (1920, 1080));
        assert_eq!(b.size, (3840, 240));
    }

    #[test]
    fn helper_cancel_drops_old_events_without_touching_another_view() {
        let mut st = ShimState::default();
        let (a, b) = (Arc::new(()), Arc::new(()));
        st.views.insert(1, View::new());
        st.views.insert(2, View::new());
        st.begin_load(1, &a);
        st.begin_load(2, &b);
        st.publish(1, &a, QueuedCallback::CloseBrowser { handle: 1 });
        st.publish(2, &b, QueuedCallback::CloseBrowser { handle: 2 });
        st.begin_load(1, &b);
        assert!(!st.owns(1, &a));
        assert!(st.owns(1, &b));
        st.publish(1, &a, QueuedCallback::FinishedRequest { handle: 1, url: CString::default() });
        st.views.remove(&1);
        st.discard_pending(1);
        assert_eq!(st.begin_load(1, &a), None);
        assert!(matches!(st.pending.pop_front(), Some(QueuedCallback::CloseBrowser { handle: 2 })));
        assert!(st.pending.is_empty());
    }

    #[test]
    fn helper_failed_start_closes_once_and_can_retry() {
        assert!(failure_hint("ERROR RENDERER").is_some());
        assert!(failure_hint("ERROR STARTUP").is_some());
        assert!(failure_hint("ERROR PIPE").is_some());
        let mut st = ShimState::default();
        let owner = Arc::new(());
        st.views.insert(7, View::new());
        st.begin_load(7, &owner);
        for _ in 0..2 {
            st.publish(7, &owner, QueuedCallback::CloseBrowser { handle: 7 });
        }
        assert_eq!(st.pending.len(), 1);
        assert_eq!(st.begin_load(7, &Arc::new(())), Some((700, 720)));
        assert!(st.pending.is_empty());
        assert!(failure_hint("ERROR WEBKIT").is_some());
        assert!(failure_hint("ERROR WEBKIT extra").is_none());
    }

    #[test]
    fn helper_broken_pipe_releases_failed_writer_only() {
        let owner = Arc::new(());
        let mut empty: [u8; 0] = [];
        let mut map = HashMap::new();
        map.insert(1, HelperProc { owner: owner.clone(), stdin: &mut empty[..], last_size: (1, 1) });
        assert!(!send_line(&mut map.get_mut(&1).unwrap().stdin, format_args!("SIZE 900 600")));
        assert!(retire_helper(&mut map, 1, &owner));
        assert!(map.is_empty());
        assert!(!retire_helper(&mut map, 1, &owner));
    }

    #[test]
    fn helper_trace_contains_only_fixed_protocol_labels() {
        assert_eq!(trace_kind("URL 1 private-fixture"), "URL");
        assert_eq!(trace_kind("ERROR private-fixture"), "ERROR");
        assert_eq!(trace_kind("private-fixture"), "UNKNOWN");
    }

    #[test]
    fn helper_delayed_resize_cannot_restore_old_size() {
        let mut st = ShimState::default();
        let owner = Arc::new(());
        st.views.insert(1, View::new());
        st.begin_load(1, &owner);
        st.views.get_mut(&1).unwrap().resize(800, 600);
        st.views.get_mut(&1).unwrap().resize(1280, 720);
        assert!(CommandLine::Size(1280, 720).current(&st, 1, &owner));
        assert!(!CommandLine::Size(800, 600).current(&st, 1, &owner));
    }

    #[test]
    fn helper_expired_result_has_no_pending_ready_callback() {
        let mut st = ShimState::default();
        st.pending.push_back(QueuedCallback::CloseBrowser { handle: 100 });
        for id in 1..=MAX_COMPLETED + 1 {
            st.queue_ready(id as u64, id as u32);
        }
        assert_eq!(st.pending.len(), MAX_COMPLETED + 1);
        assert!(matches!(st.pending.pop_front(), Some(QueuedCallback::CloseBrowser { handle: 100 })));
        assert!(matches!(st.pending.front(), Some(QueuedCallback::ApiCallCompleted(c)) if c.h_async_call == 2));
        assert_eq!(st.completed.front(), Some(&(2, 2)));
    }

    #[test]
    fn helper_foreign_pipe_cannot_release_borrowed_url() {
        let mut st = ShimState::default();
        st.delivering = Some(DeliveringCallback {
            pipe: 7,
            _url: Some(CString::new("fixture").unwrap()),
        });
        assert!(!st.release_callback(8));
        assert!(st.delivering.as_ref().unwrap()._url.is_some());
        assert!(st.release_callback(7));
        assert!(!st.release_callback(7));
    }

    #[test]
    fn helper_poll_before_pump_leaves_only_the_other_ready_notice() {
        let mut st = ShimState::default();
        st.queue_ready(101, 5);
        st.queue_ready(102, 6);
        assert_eq!(st.take_ready(102), Some(6));
        assert_eq!(st.take_ready(102), None);
        assert_eq!(st.pending.len(), 1);
        assert!(matches!(st.pending.front(), Some(QueuedCallback::ApiCallCompleted(c)) if c.h_async_call == 101));
        assert_eq!(st.take_ready(101), Some(5));
        assert!(st.pending.is_empty());
    }

    #[test]
    fn helper_invalid_load_never_spawns_a_hidden_window() {
        assert_eq!(load_target(c" \r\n\t"), None);
        assert_eq!(load_target(c"\xff"), None);
        assert_eq!(load_target(c" fixture "), Some("fixture"));
    }

    #[test]
    fn helper_cancel_skips_busy_writer_but_closes_idle_pipe() {
        let input = Arc::new(Mutex::new(Vec::<u8>::new()));
        let proc = || HelperProc {
            owner: Arc::new(()),
            stdin: input.clone(),
            last_size: (700, 720),
        };
        {
            let busy = input.lock().unwrap();
            close_pipe(proc());
            assert!(busy.is_empty());
            assert_eq!(Arc::strong_count(&input), 1);
        }
        close_pipe(proc());
        assert_eq!(input.lock().unwrap().as_slice(), b"CLOSE\n");
    }

    #[test]
    fn helper_partial_exit_cannot_complete_navigation() {
        let mut st = ShimState::default();
        let owner = Arc::new(());
        st.queue_ready(1, 7);
        let id = st.take_ready(1).unwrap();
        st.begin_load(id, &owner);
        let mut input = &b"START 0 first\r\nURL bad junk\nURL 1 next\nFINISHED truncated"[..];
        let mut buf = String::new();
        while let Some(line) = next_reply(&mut input, &mut buf) {
            if let Some(event) = navigation_reply(id, line) {
                st.publish(id, &owner, event);
            }
        }
        st.publish(id, &owner, QueuedCallback::CloseBrowser { handle: id });
        assert!(matches!(st.pending.pop_front(), Some(QueuedCallback::StartRequest { is_redirect: false, .. })));
        assert!(matches!(st.pending.pop_front(), Some(QueuedCallback::UrlChanged { is_redirect: true, .. })));
        assert!(matches!(st.pending.pop_front(), Some(QueuedCallback::CloseBrowser { handle: 7 })));
        assert!(st.pending.is_empty());
        assert!(navigation_reply(id, "FINISHED final").is_some());
    }

    #[test]
    fn create_browser_completes_with_html_browser_ready() {
        let call = html_create_browser(std::ptr::null_mut(), std::ptr::null(), std::ptr::null());
        assert!(is_fake_call(call));
        assert!(has_api_call_result(call));

        let mut msg = CallbackMsg {
            h_steam_user: 0,
            i_callback: 0,
            pub_param: std::ptr::null_mut(),
            cub_param: 0,
        };
        assert_eq!(unsafe { my_bget_callback(1, &mut msg) }, 1);
        assert_eq!(msg.i_callback, K_I_STEAM_API_CALL_COMPLETED);
        assert_eq!(msg.cub_param as usize, size_of::<SteamApiCallCompleted>());
        let completed = unsafe { *(msg.pub_param as *const SteamApiCallCompleted) };
        assert_eq!(completed.h_async_call, call);
        assert_eq!(completed.i_callback, K_I_HTML_BROWSER_READY);
        assert_eq!(completed.cub_param, 4);

        unsafe { my_free_last_callback(1) };

        let mut handle: u32 = 0;
        let mut failed: u8 = 0;
        let short = unsafe {
            my_get_api_call_result(1, call, (&raw mut handle).cast(), 3, K_I_HTML_BROWSER_READY, &mut failed)
        };
        assert_eq!((short, failed, handle), (0, 1, 0));
        assert!(has_api_call_result(call));
        let ok = unsafe {
            my_get_api_call_result(
                1,
                call,
                (&raw mut handle).cast::<c_void>(),
                4,
                K_I_HTML_BROWSER_READY,
                &mut failed,
            )
        };
        assert_eq!(ok, 1);
        assert_eq!(failed, 0);
        assert!(handle >= 1);
    }

    #[test]
    fn wraps_expected_steamclient_versions_only() {
        assert!(should_wrap_steamclient_version("SteamClient016"));
        assert!(should_wrap_steamclient_version("SteamClient017"));
        assert!(should_wrap_steamclient_version("SteamClient018"));
        assert!(should_wrap_steamclient_version("SteamClient019"));
        assert!(should_wrap_steamclient_version("SteamClient020"));
        assert!(should_wrap_steamclient_version("SteamClient021"));
        assert!(!should_wrap_steamclient_version("SteamClient022"));
        assert!(should_wrap_steamclient_version("SteamClient023"));
        assert!(!should_wrap_steamclient_version("CLIENTENGINE_INTERFACE_VERSION005"));
    }

    #[test]
    fn per_version_html_surface_slots_and_isolated_real_pointers() {
        unsafe extern "C" fn sentinel_30(_self: *mut c_void, _: usize, _: usize, _: usize, _: usize, _: usize) -> usize {
            0x3030
        }
        unsafe extern "C" fn sentinel_31(_self: *mut c_void, _: usize, _: usize, _: usize, _: usize, _: usize) -> usize {
            0x3131
        }
        #[repr(C)]
        struct FakeClient {
            vptr: *const *const c_void,
        }

        let mut fake_vt_17 = [std::ptr::null::<c_void>(); 44];
        fake_vt_17[31] = sentinel_31 as *const c_void;
        let mut fake_17 = FakeClient { vptr: fake_vt_17.as_ptr() };

        let mut fake_vt_20 = [std::ptr::null::<c_void>(); 44];
        fake_vt_20[30] = sentinel_30 as *const c_void;
        let mut fake_20 = FakeClient { vptr: fake_vt_20.as_ptr() };

        let w17 = client_wrapper_for_version("SteamClient017").unwrap();
        let w20 = client_wrapper_for_version("SteamClient020").unwrap();
        w17.real.store((&raw mut fake_17).cast::<c_void>(), Ordering::Release);
        w20.real.store((&raw mut fake_20).cast::<c_void>(), Ordering::Release);

        // Both real pointers stay distinct.
        assert_eq!(w17.real.load(Ordering::Acquire), (&raw mut fake_17).cast::<c_void>());
        assert_eq!(w20.real.load(Ordering::Acquire), (&raw mut fake_20).cast::<c_void>());

        let ver = c"STEAMHTMLSURFACE_INTERFACE_VERSION_005";
        let html_obj_ptr = &raw const HTML_OBJ as *mut c_void;

        // SteamClient017: slot 30 is GetISteamHTMLSurface, slot 31 forwards to real client.
        unsafe {
            let w17_ptr = (w17 as *const ClientObject).cast_mut().cast::<c_void>();
            let get_html_17: GetHtmlFn = std::mem::transmute(*w17.vptr.add(30));
            assert_eq!(get_html_17(w17_ptr, 1, 1, ver.as_ptr()), html_obj_ptr);
            let fwd_31: unsafe extern "C" fn(*mut c_void, usize, usize, usize, usize, usize) -> usize =
                std::mem::transmute(*w17.vptr.add(31));
            assert_eq!(fwd_31(w17_ptr, 0, 0, 0, 0, 0), 0x3131);
        }

        // SteamClient020: slot 31 is GetISteamHTMLSurface, slot 30 (GetISteamMusicRemote) forwards to real client.
        unsafe {
            let w20_ptr = (w20 as *const ClientObject).cast_mut().cast::<c_void>();
            let get_html_20: GetHtmlFn = std::mem::transmute(*w20.vptr.add(31));
            assert_eq!(get_html_20(w20_ptr, 1, 1, ver.as_ptr()), html_obj_ptr);
            let fwd_30: unsafe extern "C" fn(*mut c_void, usize, usize, usize, usize, usize) -> usize =
                std::mem::transmute(*w20.vptr.add(30));
            assert_eq!(fwd_30(w20_ptr, 0, 0, 0, 0, 0), 0x3030);
        }

        // SteamClient021 uses slot 29 and SteamClient023 uses slot 27.
        for (name, slot) in [("SteamClient021", 29usize), ("SteamClient023", 27usize)] {
            let w = client_wrapper_for_version(name).unwrap();
            unsafe {
                let w_ptr = (w as *const ClientObject).cast_mut().cast::<c_void>();
                let get_html: GetHtmlFn = std::mem::transmute(*w.vptr.add(slot));
                assert_eq!(get_html(w_ptr, 1, 1, ver.as_ptr()), html_obj_ptr);
            }
        }
    }

    #[test]
    fn html_callback_layouts_match_linux_steamworks_abi() {
        assert_eq!(size_of::<HtmlCloseBrowser>(), 4);
        assert_eq!(size_of::<HtmlStartRequest>(), 32);
        assert_eq!(std::mem::offset_of!(HtmlStartRequest, pch_url), 0x04);
        assert_eq!(std::mem::offset_of!(HtmlStartRequest, pch_target), 0x0c);
        assert_eq!(std::mem::offset_of!(HtmlStartRequest, pch_post_data), 0x14);
        assert_eq!(std::mem::offset_of!(HtmlStartRequest, b_is_redirect), 0x1c);

        assert_eq!(size_of::<HtmlUrlChanged>(), 36);
        assert_eq!(std::mem::offset_of!(HtmlUrlChanged, pch_url), 0x04);
        assert_eq!(std::mem::offset_of!(HtmlUrlChanged, pch_post_data), 0x0c);
        assert_eq!(std::mem::offset_of!(HtmlUrlChanged, b_is_redirect), 0x14);
        assert_eq!(std::mem::offset_of!(HtmlUrlChanged, pch_page_title), 0x18);
        assert_eq!(std::mem::offset_of!(HtmlUrlChanged, b_new_navigation), 0x20);

        assert_eq!(size_of::<HtmlFinishedRequest>(), 20);
        assert_eq!(std::mem::offset_of!(HtmlFinishedRequest, pch_url), 0x04);
        assert_eq!(std::mem::offset_of!(HtmlFinishedRequest, pch_page_title), 0x0c);
    }
}
