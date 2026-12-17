//! A stand-in for Valve's `steamclient64.dll`.
//!
//! A game's `steam_api64.dll` doesn't talk to Steam itself: it loads the
//! steamclient DLL named in `HKCU\Software\Valve\Steam\ActiveProcess`
//! (`SteamClientDll64`), calls `CreateInterface("SteamClient0xx")` and then
//! uses C++ interfaces (ISteamUser, ISteamUserStats…) plus a few plain
//! exports for callbacks (`Steam_BGetCallback`, `Steam_GetAPICallResult`…).
//!
//! Aurora points that registry value at this DLL for games it starts
//! (games without anti-cheat only) and gives them `STEAMINRUST_IPC`, the pipe
//! and token to reach the app. This DLL answers the game from what the app
//! sends over that pipe.
//!
//! The Odin guest build requires Aurora's loopback endpoint. Without one the
//! exports return failure and never look for a client in the Steam registry.
//! The regular desktop build keeps upstream forwarding for other processes.

#![allow(clippy::missing_safety_doc)]

pub mod protocol;

/// Vtable slot of an interface method (for test tools that call the DLL
/// directly, like the probe example).
#[doc(hidden)]
pub fn slot_of(version: &str, method: &str) -> Option<usize> {
    vt::target_layout(version)?.1.iter().position(|m| *m == method)
}

mod extras;
mod gameserver;
mod gns;
mod ifaces;
mod input;
mod inventory;
mod ipc;
mod jingle;
mod lobby;
pub mod overlay;
mod p2p;
mod recv_queue;
mod pads;
mod legacy;
#[cfg(windows)]
mod synthetic_input;
#[allow(dead_code)]
mod pads_shm;
mod pseudotcp;
mod screenshots;
mod servers;
mod sns;
mod state;
mod tables;
mod trace;
#[cfg(any(all(windows, target_arch = "x86"), test))]
mod tables32;
mod tables_old;
mod ugc;
mod vt;
mod win;

use std::ffi::c_char;
use std::sync::OnceLock;

pub(crate) fn debug_ipc_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("STEAMINRUST_DEBUG_IPC").ok().as_deref() == Some("1"))
}

pub mod logfile {
    use std::io::Write;

    pub fn write(args: std::fmt::Arguments) {
        let Some(path) = std::env::var_os(crate::protocol::ENV_LOG) else { return };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
            let _ = writeln!(f, "[{t} pid {}] {args}", std::process::id());
        }
    }

    pub fn debug_ipc(args: std::fmt::Arguments) {
        write(args);
        if crate::debug_ipc_enabled() {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
            eprintln!("[{t} steamclient pid {}] {args}", std::process::id());
        }
    }
}

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::logfile::write(format_args!($($a)*)) };
}

enum Mode {
    /// A game Aurora started: we answer.
    Ours,
    #[cfg(feature = "odin-standalone")]
    Unavailable,
    #[cfg(not(feature = "odin-standalone"))]
    Forward(usize),
}

fn mode() -> &'static Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    MODE.get_or_init(|| {
        if ipc::target().is_some() {
            let build = if cfg!(feature = "odin-standalone") { "odin-standalone" } else { "default" };
            logfile::debug_ipc(format_args!(
                "steamclient: mode=Ours build={build} app={}",
                state::env_app_id()
            ));
            Mode::Ours
        } else {
            #[cfg(feature = "odin-standalone")]
            {
                logfile::debug_ipc(format_args!(
                    "steamclient: mode=Unavailable build=odin-standalone — missing or invalid STEAMINRUST_IPC loopback endpoint (app {})",
                    state::env_app_id()
                ));
                Mode::Unavailable
            }
            #[cfg(not(feature = "odin-standalone"))]
            Mode::Forward(win::load_real_steamclient())
        }
    })
}

#[cfg(not(feature = "odin-standalone"))]
type Raw8 = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> usize;

/// Each export: forward to Valve's DLL in forward mode, else run ours.
/// Exports take at most eight pointer-sized slots; extra ones are just
/// ignored by the callee (the caller cleans up, x64 and 32-bit cdecl alike).
macro_rules! exports {
    ($($name:ident => $ours:expr;)*) => {$(
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize, g: usize, h: usize) -> usize {
            match mode() {
                #[cfg(feature = "odin-standalone")]
                Mode::Unavailable => 0,
                #[cfg(not(feature = "odin-standalone"))]
                Mode::Forward(module) => match win::proc_address(*module, stringify!($name)) {
                    0 => 0,
                    p => unsafe { std::mem::transmute::<usize, Raw8>(p)(a, b, c, d, e, f, g, h) },
                },
                Mode::Ours => {
                    let _ = (g, h);
                    let ours: fn(usize, usize, usize, usize, usize, usize) -> usize = $ours;
                    let r = ours(a, b, c, d, e, f);
                    trace::export(stringify!($name), [a, b, c], r);
                    r
                }
            }
        }
    )*};
}

/// Steam_GetAPICallResult(pipe, call, buffer, size, expected callback,
/// *failed). Typed, because the 64-bit call handle takes two stack slots
/// on 32-bit and would shift the generic six-argument form.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Steam_GetAPICallResult(pipe: i32, call: u64, buf: *mut u8, size: i32, expected: i32, failed: *mut bool) -> bool {
    #[cfg(feature = "odin-standalone")]
    let _ = pipe;
    #[cfg(not(feature = "odin-standalone"))]
    type Real = unsafe extern "C" fn(i32, u64, *mut u8, i32, i32, *mut bool) -> bool;
    match mode() {
        #[cfg(feature = "odin-standalone")]
        Mode::Unavailable => false,
        #[cfg(not(feature = "odin-standalone"))]
        Mode::Forward(module) => match win::proc_address(*module, "Steam_GetAPICallResult") {
            0 => false,
            p => unsafe { std::mem::transmute::<usize, Real>(p)(pipe, call, buf, size, expected, failed) },
        },
        Mode::Ours => ifaces::call_result(call, buf, size, expected, failed),
    }
}

/// CallbackMsg_t
#[repr(C)]
struct CallbackMsg {
    user: i32,
    callback: i32,
    param: *mut u8,
    size: i32,
}

fn create_interface(version: usize, err: usize) -> usize {
    let p = ifaces::interface(version as *const c_char);
    if err != 0 {
        // Valve's CreateInterface convention: 0 = IFACE_OK, 1 = IFACE_FAILED.
        // Always initialize *err so callers passing an uninitialized stack slot
        // (e.g. Steamworks.NET / Unity games like TUNIC) don't spuriously fail SteamAPI_Init.
        let code = if p.is_null() { 1 } else { 0 };
        unsafe { (err as *mut i32).write_unaligned(code) };
    }
    if debug_ipc_enabled() {
        let name = if version == 0 {
            "<null>".to_string()
        } else {
            unsafe { std::ffi::CStr::from_ptr(version as *const c_char) }.to_string_lossy().into_owned()
        };
        logfile::debug_ipc(format_args!(
            "CreateInterface({name}) -> {}",
            if p.is_null() { "null (IFACE_FAILED)" } else { "ok (IFACE_OK)" }
        ));
    }
    if !p.is_null() {
        // Our threads start below: never let the DLL be unloaded under them.
        static PINNED: std::sync::Once = std::sync::Once::new();
        PINNED.call_once(win::pin_self);
        // Load the session now so GetAppID and friends are right from the start.
        if state::ensure_session() {
            // Draw the Shift+Tab overlay inside the game (see overlay/).
            overlay::start();
            // PlayStation/Switch pads the app reads, as XInput pads.
            pads::install();
            steam_drm_check(version);
        }
    }
    p as usize
}

fn normalize_module_name(m: &str) -> String {
    m.rsplit(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase()
}

fn is_steam_api_module(name: &str) -> bool {
    name.ends_with(".dll") && name.starts_with("steam_api")
}

fn is_auxiliary_steam_module(name: &str) -> bool {
    name.ends_with(".dll")
        && (name.starts_with("gameoverlayrenderer")
            || name.starts_with("steamclient")
            || name.starts_with("lsteamclient"))
}

fn is_os_or_bridge_module(name: &str) -> bool {
    if !name.ends_with(".dll") {
        return false;
    }
    matches!(
        name,
        "ntdll.dll" | "kernelbase.dll" | "kernel32.dll" | "libwow64fex.dll" | "libarm64ecfex.dll"
    ) || name.starts_with("wow64")
        || name.starts_with("arm64ec")
        || name.starts_with("fex")
        || name.starts_with("wine")
        || name.starts_with("xtajit")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DrmCheckOutcome {
    /// `steam_api*.dll` is directly on the call stack (normal post-OEP Steamworks call).
    SteamworksVerified,
    /// Auxiliary Steam/Wine/32-bit/unmapped frame: never trigger DRM and never latch.
    Ambiguous,
    /// Non-Steamworks PE module (or unmapped native 64-bit Windows code) calling `CreateInterface`.
    DrmOffender(String),
}

/// Process-lifetime atomic state machine for `steam_drm_check`.
///
/// Real SteamStub DRM runs before the game's original entry point (OEP), before
/// `steam_api*.dll` ever calls `CreateInterface`. Once a verified `steam_api*.dll`
/// call has been observed, subsequent tail-calls (e.g. Unity IL2CPP
/// `GameAssembly.dll` -> `steam_api64.dll!SteamInternal_CreateInterface` JMP ->
/// `steamclient64.dll!CreateInterface`) are permanently disarmed.
struct DrmCheckState(std::sync::atomic::AtomicU8);

#[derive(Debug, Clone, PartialEq, Eq)]
enum DrmCheckDecision {
    AlreadyDone,
    LatchedSteamApi,
    IgnoreAmbiguous,
    SendSteamDrm(String),
}

impl DrmCheckState {
    const UNCHECKED: u8 = 0;
    const STEAM_API_SEEN: u8 = 1;
    const DRM_SENT: u8 = 2;

    const fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(Self::UNCHECKED))
    }

    fn is_terminal(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire) != Self::UNCHECKED
    }

    fn observe(&self, outcome: DrmCheckOutcome) -> DrmCheckDecision {
        use std::sync::atomic::Ordering;
        match outcome {
            DrmCheckOutcome::SteamworksVerified => {
                match self.0.compare_exchange(
                    Self::UNCHECKED,
                    Self::STEAM_API_SEEN,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => DrmCheckDecision::LatchedSteamApi,
                    Err(_) => DrmCheckDecision::AlreadyDone,
                }
            }
            DrmCheckOutcome::Ambiguous => {
                if self.is_terminal() {
                    DrmCheckDecision::AlreadyDone
                } else {
                    DrmCheckDecision::IgnoreAmbiguous
                }
            }
            DrmCheckOutcome::DrmOffender(offender) => {
                match self.0.compare_exchange(
                    Self::UNCHECKED,
                    Self::DRM_SENT,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => DrmCheckDecision::SendSteamDrm(offender),
                    Err(_) => DrmCheckDecision::AlreadyDone,
                }
            }
        }
    }
}

/// Classify a captured stack trace for SteamStub / packer DRM.
///
/// Returns `DrmCheckOutcome::SteamworksVerified` strictly when `steam_api*.dll`
/// is on the stack, `DrmCheckOutcome::Ambiguous` for auxiliary Steam DLLs or
/// ambiguous Wine/Proton/FEX/32-bit unwinds, and `DrmCheckOutcome::DrmOffender`
/// when a non-Steamworks PE module (or unmapped native 64-bit Windows code)
/// calls `CreateInterface` directly.
fn classify_steam_drm_stack(
    ours: Option<&str>,
    frames: &[Option<String>],
    is_wine: bool,
    is_64bit: bool,
) -> DrmCheckOutcome {
    let ours_norm = ours.map(normalize_module_name);
    let non_ours: Vec<Option<String>> = frames
        .iter()
        .filter_map(|frame| match frame {
            Some(m) => {
                let norm = normalize_module_name(m);
                if ours_norm.as_deref() == Some(norm.as_str()) {
                    None
                } else {
                    Some(Some(norm))
                }
            }
            None => Some(None),
        })
        .collect();

    // `steam_api*.dll` on the stack verifies normal post-OEP Steamworks init.
    if non_ours.iter().any(|f| f.as_deref().is_some_and(is_steam_api_module)) {
        return DrmCheckOutcome::SteamworksVerified;
    }

    // Auxiliary Steam/overlay/bridge DLLs are non-DRM but must NOT latch.
    if non_ours.iter().any(|f| f.as_deref().is_some_and(is_auxiliary_steam_module)) {
        return DrmCheckOutcome::Ambiguous;
    }

    // Skip OS / Wine / FEX-EMU bridge DLLs to locate the first real caller frame.
    let first_caller = non_ours.iter().find(|frame| match frame {
        Some(name) => !is_os_or_bridge_module(name),
        None => true,
    });

    match first_caller {
        // Code mapped by hand (SteamStub's loader). On 32-bit without frame
        // pointers, or under Wine/Proton (e.g. ARM64 FEX-EMU JIT/thunk frames),
        // stack walks can land outside any PE module, so never restart on a guess.
        Some(None) => {
            if is_64bit && !is_wine {
                DrmCheckOutcome::DrmOffender("code outside any module".to_owned())
            } else {
                DrmCheckOutcome::Ambiguous
            }
        }
        // A real PE module (e.g. game.exe or packer.dll) with no Steamworks DLL on stack.
        Some(Some(real_pe)) => DrmCheckOutcome::DrmOffender(real_pe.clone()),
        // Couldn't tell: never restart a game on a guess.
        None => DrmCheckOutcome::Ambiguous,
    }
}

fn format_stack_frames(ours: Option<&str>, frames: &[Option<String>]) -> String {
    let ours_norm = ours.map(normalize_module_name);
    frames
        .iter()
        .filter_map(|frame| match frame {
            Some(m) => {
                let norm = normalize_module_name(m);
                if ours_norm.as_deref() == Some(norm.as_str()) {
                    None
                } else {
                    Some(norm)
                }
            }
            None => Some("<unmapped>".to_owned()),
        })
        .take(8)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Games reach Steam through steam_api. CreateInterface called from anywhere
/// else at startup is Steam's DRM wrapper (SteamStub, or a packer carrying
/// it, like PRAGMATA's) checking for Valve's client: it would show
/// "Application load error 3:0000065432", so tell Aurora, which
/// restarts the game on Valve's engine. (Where the version string lives says
/// nothing: Unity games' steam_api passes one from the game.)
fn steam_drm_check(version: usize) {
    static LOADED: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);
    static STATE: DrmCheckState = DrmCheckState::new();
    let since_load = LOADED.elapsed();
    if !cfg!(windows) || since_load > std::time::Duration::from_secs(60) || STATE.is_terminal() {
        return;
    }
    let (ours, frames) = crate::win::caller_modules();
    let is_wine = crate::win::running_under_wine();
    let is_64bit = cfg!(target_pointer_width = "64");
    let outcome = classify_steam_drm_stack(ours.as_deref(), &frames, is_wine, is_64bit);
    // Apply the atomic latch/transition unconditionally BEFORE any debug-log early return.
    let decision = STATE.observe(outcome);
    let debug_ipc = debug_ipc_enabled();
    let sending = matches!(&decision, DrmCheckDecision::SendSteamDrm(_));
    if !debug_ipc && !sending {
        return;
    }
    let name = if version == 0 {
        "<null>".to_owned()
    } else {
        unsafe { std::ffi::CStr::from_ptr(version as *const c_char) }.to_string_lossy().into_owned()
    };
    let stack = format_stack_frames(ours.as_deref(), &frames);
    if debug_ipc {
        let (drm, latched, offender) = match &decision {
            DrmCheckDecision::SendSteamDrm(from) => (true, false, from.as_str()),
            DrmCheckDecision::LatchedSteamApi => (false, true, "<none>"),
            DrmCheckDecision::IgnoreAmbiguous | DrmCheckDecision::AlreadyDone => (false, false, "<none>"),
        };
        logfile::debug_ipc(format_args!(
            "steam_drm_check({name}): drm={drm} latched={latched} offender={offender} wine={is_wine} 64bit={is_64bit} stack=[{stack}]",
        ));
    }
    if let DrmCheckDecision::SendSteamDrm(from) = decision {
        log!("Steam DRM: {name} asked for from {from} (wine={is_wine}, stack=[{stack}])");
        std::thread::spawn(|| crate::ipc::request(crate::protocol::Request::SteamDrm));
    }
}

fn get_callback(_pipe: usize, msg: usize) -> usize {
    let msg = msg as *mut CallbackMsg;
    if msg.is_null() {
        return 0;
    }
    // Networking callbacks the game set as functions run here, on its thread.
    sns::run_callbacks();
    state::run_game_thread_tasks();
    let mut g = state::lock();
    let Some((callback, data)) = g.queue.pop_front() else { return 0 };
    g.current = Some(data);
    let cur = g.current.as_mut().expect("just set");
    unsafe { msg.write_unaligned(CallbackMsg { user: 1, callback, param: cur.as_mut_ptr(), size: cur.len() as i32 }) };
    1
}

fn free_last_callback(_pipe: usize) -> usize {
    state::lock().current = None;
    1
}

fn known_interface(version: usize) -> usize {
    let v = version as *const c_char;
    if v.is_null() {
        return 0;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(v) }.to_string_lossy();
    let known = vt::layout(&name).is_some();
    if !known {
        log!("game asked about unknown interface {name}");
    }
    known as usize
}

fn connected() -> usize {
    state::ensure_session() as usize
}

exports! {
    CreateInterface => |a, b, _, _, _, _| create_interface(a, b);
    Steam_BGetCallback => |a, b, _, _, _, _| get_callback(a, b);
    Steam_FreeLastCallback => |a, _, _, _, _, _| free_last_callback(a);
    Steam_IsKnownInterface => |a, _, _, _, _, _| known_interface(a);
    Steam_NotifyMissingInterface => |_, b, _, _, _, _| { known_interface(b); 0 };
    Steam_CreateSteamPipe => |_, _, _, _, _, _| 1;
    Steam_BReleaseSteamPipe => |_, _, _, _, _, _| 1;
    Steam_ConnectToGlobalUser => |_, _, _, _, _, _| connected();
    Steam_CreateGlobalUser => |a, _, _, _, _, _| { if a != 0 { unsafe { (a as *mut i32).write_unaligned(1) } } connected() };
    Steam_CreateLocalUser => |a, _, _, _, _, _| { if a != 0 { unsafe { (a as *mut i32).write_unaligned(1) } } 1 };
    Steam_ReleaseUser => |_, _, _, _, _, _| 0;
    Steam_BConnected => |_, _, _, _, _, _| connected();
    Steam_BLoggedOn => |_, _, _, _, _, _| (connected() != 0 && state::lock().session.as_ref().is_some_and(|s| !s.offline)) as usize;
    Steam_ReleaseThreadLocalMemory => |_, _, _, _, _, _| 0;
    Steam_SetLocalIPBinding => |_, _, _, _, _, _| 0;
    Steam_LogOn => |_, _, _, _, _, _| 0;
    Steam_LogOff => |_, _, _, _, _, _| 0;
    Steam_InitiateGameConnection => |_, _, _, _, _, _| 0;
    Steam_TerminateGameConnection => |_, _, _, _, _, _| 0;
    Steam_GetGSHandle => |_, _, _, _, _, _| 0;
    Steam_GSBLoggedOn => |_, _, _, _, _, _| 0;
    Steam_GSBSecure => |_, _, _, _, _, _| 0;
    Steam_GSGetSteamID => |_, _, _, _, _, _| 0;
    Steam_GSLogOff => |_, _, _, _, _, _| 0;
    Steam_GSLogOn => |_, _, _, _, _, _| 0;
    Steam_GSRemoveUserConnect => |_, _, _, _, _, _| 0;
    Steam_GSSendSteam2UserConnect => |_, _, _, _, _, _| 0;
    Steam_GSSendSteam3UserConnect => |_, _, _, _, _, _| 0;
    Steam_GSSendUserDisconnect => |_, _, _, _, _, _| 0;
    Steam_GSSendUserStatusResponse => |_, _, _, _, _, _| 0;
    Steam_GSSetServerType => |_, _, _, _, _, _| 0;
    Steam_GSSetSpawnCount => |_, _, _, _, _, _| 0;
    Steam_GSUpdateStatus => |_, _, _, _, _, _| 0;
    Steam_GSGetSteam2GetEncryptionKeyToSendToNewClient => |_, _, _, _, _, _| 0;
    Breakpad_SteamMiniDumpInit => |_, _, _, _, _, _| 0;
    Breakpad_SteamSendMiniDump => |_, _, _, _, _, _| 0;
    Breakpad_SteamSetAppID => |_, _, _, _, _, _| 0;
    Breakpad_SteamSetSteamID => |_, _, _, _, _, _| 0;
    Breakpad_SteamWriteMiniDumpSetComment => |_, _, _, _, _, _| 0;
    Breakpad_SteamWriteMiniDumpUsingExceptionInfoWithBuildId => |_, _, _, _, _, _| 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn create_interface_sets_return_code_for_ok_and_failed() {
        let valid = CString::new("SteamClient020").unwrap();
        let mut err: i32 = 0x55aa;
        let ptr = create_interface(valid.as_ptr() as usize, (&mut err as *mut i32) as usize);
        assert_ne!(ptr, 0, "known SteamClient interface must return non-null vtable");
        assert_eq!(err, 0, "IFACE_OK (0) must be written to *pReturnCode on success");

        let unknown = CString::new("NoSuchInterface999").unwrap();
        let mut err_fail: i32 = 0;
        let null_ptr = create_interface(unknown.as_ptr() as usize, (&mut err_fail as *mut i32) as usize);
        assert_eq!(null_ptr, 0);
        assert_eq!(err_fail, 1, "IFACE_FAILED (1) must be written to *pReturnCode on failure");
    }

    fn s(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    #[test]
    fn steam_drm_normal_steam_api64_caller_is_allowed() {
        let frames = [
            s("steamclient64.dll"),
            s("C:\\Game\\Steam_API64.DLL"),
            s("game.exe"),
        ];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, false, true),
            DrmCheckOutcome::SteamworksVerified
        );
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, true, true),
            DrmCheckOutcome::SteamworksVerified
        );
    }

    #[test]
    fn steam_drm_bridge_and_trampoline_frames_before_steam_api_are_allowed() {
        let frames = [
            s("steamclient64.dll"),
            s("ntdll.dll"),
            s("libwow64fex.dll"),
            s("libarm64ecfex.dll"),
            None,
            s("steam_api64.dll"),
            s("tunic.exe"),
        ];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, true, true),
            DrmCheckOutcome::SteamworksVerified
        );
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, false, true),
            DrmCheckOutcome::SteamworksVerified
        );
    }

    #[test]
    fn steam_drm_wine_64bit_unmapped_only_unwind_is_not_drm() {
        let frames = [
            s("steamclient64.dll"),
            s("ntdll.dll"),
            s("libwow64fex.dll"),
            None,
            None,
        ];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, true, true),
            DrmCheckOutcome::Ambiguous
        );
    }

    #[test]
    fn steam_drm_native_64bit_unmapped_caller_is_drm() {
        let frames = [s("steamclient64.dll"), None];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, false, true),
            DrmCheckOutcome::DrmOffender("code outside any module".to_owned())
        );
    }

    #[test]
    fn steam_drm_32bit_unmapped_caller_is_not_drm() {
        let frames = [s("steamclient.dll"), None];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient.dll"), &frames, false, false),
            DrmCheckOutcome::Ambiguous
        );
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient.dll"), &frames, true, false),
            DrmCheckOutcome::Ambiguous
        );
    }

    #[test]
    fn steam_drm_pe_backed_stub_or_packer_triggers_on_native_and_wine() {
        let game_frames = [s("steamclient64.dll"), s("ntdll.dll"), s("game.exe")];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &game_frames, false, true),
            DrmCheckOutcome::DrmOffender("game.exe".to_owned())
        );
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &game_frames, true, true),
            DrmCheckOutcome::DrmOffender("game.exe".to_owned())
        );

        let packer_frames = [
            s("steamclient64.dll"),
            s("kernelbase.dll"),
            s("libarm64ecfex.dll"),
            s("packer.dll"),
            s("game.exe"),
        ];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &packer_frames, false, true),
            DrmCheckOutcome::DrmOffender("packer.dll".to_owned())
        );
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &packer_frames, true, true),
            DrmCheckOutcome::DrmOffender("packer.dll".to_owned())
        );
    }

    #[test]
    fn steam_drm_fexgame_exe_is_not_skipped_as_fex_bridge_dll() {
        let frames = [s("steamclient64.dll"), s("fexgame.exe")];
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, false, true),
            DrmCheckOutcome::DrmOffender("fexgame.exe".to_owned())
        );
        assert_eq!(
            classify_steam_drm_stack(Some("steamclient64.dll"), &frames, true, true),
            DrmCheckOutcome::DrmOffender("fexgame.exe".to_owned())
        );
    }

    #[test]
    fn steam_drm_state_triggers_immediately_on_call_1_steamstub() {
        let state = DrmCheckState::new();
        assert!(!state.is_terminal());
        let call1 = classify_steam_drm_stack(
            Some("steamclient64.dll"),
            &[s("steamclient64.dll"), s("ntdll.dll"), s("game.exe")],
            true,
            true,
        );
        assert_eq!(state.observe(call1), DrmCheckDecision::SendSteamDrm("game.exe".to_owned()));
        assert!(state.is_terminal());
        // Duplicate DRM calls do not emit a second Request::SteamDrm.
        let call2 = classify_steam_drm_stack(
            Some("steamclient64.dll"),
            &[s("steamclient64.dll"), s("game.exe")],
            true,
            true,
        );
        assert_eq!(state.observe(call2), DrmCheckDecision::AlreadyDone);
    }

    #[test]
    fn steam_drm_state_latches_on_steam_api_and_allows_unity_il2cpp_tail_call() {
        // Exact Round 30 Odin 3 TUNIC (#553420) sequence:
        // Call 1/2: steam_api64.dll on stack -> latches STEAM_API_SEEN.
        // Call 3 (51 ms later): GameAssembly.dll tail-call removes steam_api64.dll from unwind.
        let state = DrmCheckState::new();
        let call1 = classify_steam_drm_stack(
            Some("steamclient64.dll"),
            &[
                s("steamclient64.dll"),
                s("ntdll.dll"),
                s("steam_api64.dll"),
                s("gameassembly.dll"),
            ],
            true,
            true,
        );
        assert_eq!(state.observe(call1), DrmCheckDecision::LatchedSteamApi);
        assert!(state.is_terminal());

        let call3_tail = classify_steam_drm_stack(
            Some("steamclient64.dll"),
            &[
                s("steamclient64.dll"),
                s("ntdll.dll"),
                s("gameassembly.dll"),
                s("unityplayer.dll"),
            ],
            true,
            true,
        );
        assert_eq!(state.observe(call3_tail), DrmCheckDecision::AlreadyDone);
    }

    #[test]
    fn steam_drm_state_ambiguous_wine_unmapped_does_not_latch_before_packer() {
        let state = DrmCheckState::new();
        let call1 = classify_steam_drm_stack(
            Some("steamclient64.dll"),
            &[s("steamclient64.dll"), s("ntdll.dll"), s("libwow64fex.dll"), None],
            true,
            true,
        );
        assert_eq!(call1, DrmCheckOutcome::Ambiguous);
        assert_eq!(state.observe(call1), DrmCheckDecision::IgnoreAmbiguous);
        assert!(!state.is_terminal());

        let call2 = classify_steam_drm_stack(
            Some("steamclient64.dll"),
            &[s("steamclient64.dll"), s("ntdll.dll"), s("packer.dll")],
            true,
            true,
        );
        assert_eq!(state.observe(call2), DrmCheckDecision::SendSteamDrm("packer.dll".to_owned()));
        assert!(state.is_terminal());
    }

    #[test]
    fn steam_drm_state_auxiliary_steam_dlls_do_not_latch_before_packer() {
        for aux in ["lsteamclient.dll", "gameoverlayrenderer64.dll", "steamclient.dll"] {
            let state = DrmCheckState::new();
            let call1 = classify_steam_drm_stack(
                Some("steamclient64.dll"),
                &[s("steamclient64.dll"), s(aux), s("game.exe")],
                true,
                true,
            );
            assert_eq!(call1, DrmCheckOutcome::Ambiguous, "{aux} must stay Ambiguous");
            assert_eq!(state.observe(call1), DrmCheckDecision::IgnoreAmbiguous);
            assert!(!state.is_terminal(), "{aux} must never latch STEAM_API_SEEN");

            let call2 = classify_steam_drm_stack(
                Some("steamclient64.dll"),
                &[s("steamclient64.dll"), s("packer.dll")],
                true,
                true,
            );
            assert_eq!(state.observe(call2), DrmCheckDecision::SendSteamDrm("packer.dll".to_owned()));
        }
    }
}
