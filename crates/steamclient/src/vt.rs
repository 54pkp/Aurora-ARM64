//! C++ interface objects: a pointer to a vtable of function pointers, laid
//! out to match the Steamworks headers of each version (MSVC ABI on Windows;
//! Itanium C++ ABI with header-order overloads and dual D1/D0 destructors on
//! Unix).
//!
//! Layouts come from [`crate::tables`] (method names per slot in MSVC order).
//! On Unix, [`itanium_methods`] transforms each layout to Itanium C++ ABI slot
//! order. Each slot gets our implementation when there is one, otherwise a stub
//! that returns zero (false / null / invalid handle), or for methods that
//! return a struct (CSteamID…) a zeroed struct matching the target ABI.
//!
//! 32-bit Windows games call methods with `thiscall`: `this` in ECX, arguments
//! on the stack, and the method pops them. Our methods are plain C functions
//! taking `this` first, so on 32-bit Windows each slot gets a small generated
//! trampoline that copies the arguments, calls ours, and pops the exact
//! number of bytes recorded in [`crate::tables32`].

use crate::tables::LAYOUTS;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};

pub type Fp = *const c_void;

/// `CSteamID` (8 bytes) returned by value under SysV AMD64 (`RAX`) and AAPCS64 (`X0`).
#[cfg(any(unix, test))]
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct CSteamID(pub u64);

/// `InputDigitalActionData_t` (2 bytes) returned by value on Unix.
#[cfg(any(unix, test))]
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DigitalActionData {
    pub state: u8,
    pub active: u8,
}

/// `InputAnalogActionData_t` (16 bytes) returned by value on Unix
/// (`RAX`+`RDX` on SysV AMD64, `X0`+`X1` on AAPCS64).
#[cfg(any(unix, test))]
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct AnalogActionData {
    pub mode: i32,
    pub x: f32,
    pub y: f32,
    pub active: u8,
    pub _pad: [u8; 3],
}

/// `SteamIPAddress_t` (20 bytes) returned by value on Unix
/// (hidden return pointer in `RDI` on SysV AMD64, `X8` on AAPCS64).
#[cfg(any(unix, test))]
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SteamIpAddress(pub [u8; 20]);

/// `InputMotionData_t` (40 bytes) returned by value on Unix
/// (hidden return pointer in `RDI` on SysV AMD64, `X8` on AAPCS64).
#[cfg(any(unix, test))]
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct MotionData(pub [f32; 10]);

/// ISteamClient017 (SDK 1.37–1.41), from the SDK headers, used for the even
/// older SteamClient014–016 the tables don't have. Only slot positions
/// matter; getters are resolved by version.
const CLIENT017: &[&str] = &[
    "CreateSteamPipe", "BReleaseSteamPipe", "ConnectToGlobalUser", "CreateLocalUser", "ReleaseUser", "GetISteamUser",
    "GetISteamGameServer", "SetLocalIPBinding", "GetISteamFriends", "GetISteamUtils", "GetISteamMatchmaking",
    "GetISteamMatchmakingServers", "GetISteamGenericInterface", "GetISteamUserStats", "GetISteamGameServerStats",
    "GetISteamApps", "GetISteamNetworking", "GetISteamRemoteStorage", "GetISteamScreenshots", "RunFrame", "GetIPCCallCount",
    "SetWarningMessageHook", "BShutdownIfAllPipesClosed", "GetISteamHTTP", "GetISteamUnifiedMessages", "GetISteamController",
    "GetISteamUGC", "GetISteamAppList", "GetISteamMusic", "GetISteamMusicRemote", "GetISteamHTMLSurface",
    "DEPRECATED_Set_SteamAPI_CPostAPIResultInProcess", "DEPRECATED_Remove_SteamAPI_CPostAPIResultInProcess",
    "Set_SteamAPI_CCheckCallbackRegisteredInProcess", "GetISteamInventory", "GetISteamVideo", "GetISteamParentalSettings",
];

/// Interface name and slot list for a version string, falling back to the
/// nearest known version of the same interface.
pub fn layout(version: &str) -> Option<(&'static str, &'static [&'static str])> {
    if let Some(&(_, kind, methods)) = LAYOUTS.iter().chain(crate::tables_old::OLD_LAYOUTS).find(|(v, _, _)| *v == version) {
        return Some((kind, methods));
    }
    let (prefix, num) = split_version(version);
    if prefix == "SteamClient" && num <= 17 {
        return Some(("ISteamClient", CLIENT017));
    }
    // Same interface, other version: newest one not newer than asked, else
    // the oldest newer one. Steam mostly appends methods between versions.
    let same: Vec<(u32, &'static str, &'static [&'static str])> =
        LAYOUTS.iter().filter(|(v, _, _)| split_version(v).0 == prefix).map(|(v, k, m)| (split_version(v).1, *k, *m)).collect();
    let pick = same.iter().filter(|(n, _, _)| *n <= num).max_by_key(|(n, _, _)| *n).or_else(|| same.iter().min_by_key(|(n, _, _)| *n));
    pick.map(|(_, k, m)| (*k, *m))
}

/// Interface name and slot list ordered for the current target's C++ ABI
/// (MSVC on Windows, Itanium C++ ABI on Unix).
pub fn target_layout(version: &str) -> Option<(&'static str, Vec<&'static str>)> {
    let (kind, methods) = layout(version)?;
    #[cfg(unix)]
    let methods = itanium_methods(methods);
    #[cfg(not(unix))]
    let methods = methods.to_vec();
    Some((kind, methods))
}

/// Transform an MSVC-ordered vtable slot list into Itanium C++ ABI order:
/// 1. Reverse contiguous MSVC overload runs back to C++ header declaration order.
/// 2. Expand virtual destructors (`DestructISteamHTMLSurface` and `destructor`)
///    into two consecutive slots: complete-object (D1) and deleting (D0).
#[cfg(any(unix, test))]
pub(crate) fn itanium_methods(methods: &[&'static str]) -> Vec<&'static str> {
    let mut out = Vec::with_capacity(methods.len() + 2);
    let mut i = 0;
    while i < methods.len() {
        let rest = &methods[i..];
        if rest.starts_with(&["SetPropertyFloat", "SetPropertyInt64", "SetPropertyBool", "SetPropertyString"]) {
            out.extend_from_slice(&["SetPropertyString", "SetPropertyBool", "SetPropertyInt64", "SetPropertyFloat"]);
            i += 4;
        } else if let Some(pair) = match_msvc_overload_pair(rest) {
            out.push(pair[1]);
            out.push(pair[0]);
            i += 2;
        } else if matches!(methods[i], "DestructISteamHTMLSurface" | "destructor") {
            out.push(methods[i]);
            out.push(methods[i]);
            i += 1;
        } else {
            out.push(methods[i]);
            i += 1;
        }
    }
    out
}

#[cfg(any(unix, test))]
fn match_msvc_overload_pair(rest: &[&'static str]) -> Option<[&'static str; 2]> {
    if rest.len() < 2 {
        return None;
    }
    match (rest[0], rest[1]) {
        ("GetStatFloat", "GetStatInt32")
        | ("SetStatFloat", "SetStatInt32")
        | ("GetUserStatFloat", "GetUserStatInt32")
        | ("SetUserStatFloat", "SetUserStatInt32")
        | ("GetGlobalStatDouble", "GetGlobalStatInt64")
        | ("GetGlobalStatHistoryDouble", "GetGlobalStatHistoryInt64")
        | ("GetAchievementProgressLimitsFloat", "GetAchievementProgressLimitsInt32")
        | ("CreateQueryAllUGCRequestCursor", "CreateQueryAllUGCRequestPage")
        | ("CreateQueryAllUGCRequestCursor", "CreateQueryAllUGCRequest") => Some([rest[0], rest[1]]),
        _ => None,
    }
}

/// Stack size not known for a slot.
#[cfg(any(all(windows, target_arch = "x86"), test))]
pub const UNKNOWN: u16 = 0xFFFF;

/// 32-bit layout: interface name and (method, bytes the method pops) per
/// slot. Versions the 32-bit tables don't have use the 64-bit slot names
/// with sizes looked up by method name.
#[cfg(any(all(windows, target_arch = "x86"), test))]
pub fn layout32(version: &str) -> Option<(&'static str, Vec<(&'static str, u16)>)> {
    use crate::tables32::LAYOUTS32;
    if let Some(&(_, kind, methods)) = LAYOUTS32.iter().chain(crate::tables_old::OLD_LAYOUTS32).find(|(v, _, _)| *v == version) {
        return Some((kind, methods.to_vec()));
    }
    let (kind, names) = layout(version)?;
    let sizes: HashMap<&str, u16> = LAYOUTS32.iter().filter(|(_, k, _)| *k == kind).flat_map(|(_, _, m)| m.iter().copied()).collect();
    Some((kind, names.iter().map(|n| (*n, sizes.get(n).copied().or_else(|| client_bytes(kind, n)).unwrap_or(UNKNOWN))).collect()))
}

/// ISteamClient methods by name (older versions have other slot orders).
#[cfg(any(all(windows, target_arch = "x86"), test))]
fn client_bytes(kind: &str, name: &str) -> Option<u16> {
    if kind != "ISteamClient" {
        return None;
    }
    Some(match name {
        "GetISteamUtils" => 8,
        n if n.starts_with("GetISteam") => 12,
        "CreateSteamPipe" | "RunFrame" | "GetIPCCallCount" | "BShutdownIfAllPipesClosed" | "DestroyAllInterfaces" => 0,
        "BReleaseSteamPipe"
        | "ConnectToGlobalUser"
        | "SetWarningMessageHook"
        | "Set_SteamAPI_CCheckCallbackRegisteredInProcess"
        | "DEPRECATED_Set_SteamAPI_CPostAPIResultInProcess"
        | "DEPRECATED_Remove_SteamAPI_CPostAPIResultInProcess" => 4,
        "CreateLocalUser" | "ReleaseUser" | "SetLocalIPBinding" => 8,
        _ => return None,
    })
}

#[cfg(all(windows, target_arch = "x86"))]
mod x86 {
    use super::Fp;
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualProtect(addr: *mut c_void, size: usize, new_protect: u32, old_protect: *mut u32) -> i32;
        fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
        fn FlushInstructionCache(process: *mut c_void, base: *const c_void, size: usize) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
    }

    const MEM_COMMIT_RESERVE: u32 = 0x3000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;
    const SIZE: usize = 80;

    /// thiscall -> cdecl(this, args...) -> `ret bytes`, one per slot. With a
    /// trace id, the call is logged first (see `trace::called`).
    pub fn trampolines(targets: &[(Fp, u16, Option<u32>)]) -> Vec<Fp> {
        if targets.is_empty() {
            return Vec::new();
        }
        let Some(total_len) = targets.len().checked_mul(SIZE) else {
            return targets.iter().map(|_| super::zero as Fp).collect();
        };
        // W^X: allocate RW, emit machine code, then flip to RX and flush icache.
        let mem = unsafe { VirtualAlloc(std::ptr::null_mut(), total_len, MEM_COMMIT_RESERVE, PAGE_READWRITE) } as *mut u8;
        if mem.is_null() {
            return targets.iter().map(|_| super::zero as Fp).collect();
        }
        let out: Vec<Fp> = targets
            .iter()
            .enumerate()
            .map(|(i, &(target, bytes, trace))| {
                let code = code(target as u32, bytes, trace);
                assert!(code.len() <= SIZE);
                unsafe {
                    let at = mem.add(i * SIZE);
                    std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len());
                    at as Fp
                }
            })
            .collect();
        let mut old = 0u32;
        if unsafe { VirtualProtect(mem.cast(), total_len, PAGE_EXECUTE_READ, &mut old) } == 0 {
            unsafe { VirtualFree(mem.cast(), 0, MEM_RELEASE) };
            return targets.iter().map(|_| super::zero as Fp).collect();
        }
        unsafe {
            FlushInstructionCache(GetCurrentProcess(), mem.cast(), total_len);
        }
        out
    }

    fn code(target: u32, bytes: u16, trace: Option<u32>) -> Vec<u8> {
        let k = bytes as u32;
        let mut c = vec![0x55, 0x89, 0xE5, 0x56, 0x57, 0x51]; // push ebp; mov ebp,esp; push esi; push edi; push ecx
        if let Some(id) = trace {
            // push [ebp+16]; push [ebp+12]; push [ebp+8]; push id; call trace::called; add esp,16
            c.extend_from_slice(&[0xFF, 0x75, 0x10, 0xFF, 0x75, 0x0C, 0xFF, 0x75, 0x08, 0x68]);
            c.extend_from_slice(&id.to_le_bytes());
            c.push(0xB8);
            c.extend_from_slice(&(crate::trace::called as *const () as usize as u32).to_le_bytes());
            c.extend_from_slice(&[0xFF, 0xD0, 0x83, 0xC4, 0x10]);
        }
        c.extend_from_slice(&[0x81, 0xEC]); // sub esp, k
        c.extend_from_slice(&k.to_le_bytes());
        c.extend_from_slice(&[0x89, 0xE7, 0x8D, 0x75, 0x08, 0xB9]); // mov edi,esp; lea esi,[ebp+8]; mov ecx, k/4
        c.extend_from_slice(&(k / 4).to_le_bytes());
        c.extend_from_slice(&[0xF3, 0xA5, 0xFF, 0x75, 0xF4, 0xB8]); // rep movsd; push [ebp-12] (this); mov eax, target
        c.extend_from_slice(&target.to_le_bytes());
        c.extend_from_slice(&[0xFF, 0xD0, 0x8D, 0x65, 0xF8, 0x5F, 0x5E, 0x5D, 0xC2]); // call eax; lea esp,[ebp-8]; pop edi; pop esi; pop ebp; ret k
        c.extend_from_slice(&bytes.to_le_bytes());
        c
    }

    #[cfg(test)]
    mod tests {
        use std::ffi::c_void;

        type F = unsafe extern "thiscall" fn(*mut u8, u32, u64, f32) -> u64;

        #[repr(C)]
        struct MemoryBasicInformation {
            base_address: *mut c_void,
            allocation_base: *mut c_void,
            allocation_protect: u32,
            region_size: usize,
            state: u32,
            protect: u32,
            kind: u32,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualQuery(addr: *const c_void, info: *mut MemoryBasicInformation, len: usize) -> usize;
        }

        extern "C" fn sum(this: *mut u8, a: u32, b: u64, c: f32) -> u64 {
            this as u64 + a as u64 + b + c as u64
        }

        #[test]
        fn thiscall_reaches_cdecl_and_is_not_rwx() {
            let t = super::trampolines(&[(sum as super::Fp, 16, None)]);
            let mut info: MemoryBasicInformation = unsafe { std::mem::zeroed() };
            let queried = unsafe { VirtualQuery(t[0], &mut info, size_of::<MemoryBasicInformation>()) };
            assert_ne!(queried, 0);
            assert_eq!(info.protect, 0x20, "trampoline page must be PAGE_EXECUTE_READ (0x20), not RWX");
            let f: F = unsafe { std::mem::transmute(t[0]) };
            assert_eq!(unsafe { f(100 as *mut u8, 1, 1 << 40, 2.0) }, 100 + 1 + (1 << 40) + 2);
        }
    }
}

/// The implementation name for a method whose argument types changed between
/// versions while its name stayed the same.
fn versioned(version: &str, kind: &str, method: &'static str) -> &'static str {
    let (_, num) = split_version(version);
    match (kind, method) {
        // int32* outputs until 013, uint64* from 014 on.
        ("ISteamRemoteStorage", "GetQuota") if num < 14 => "GetQuota32",
        _ => method,
    }
}

fn split_version(v: &str) -> (&str, u32) {
    let digits = v.len() - v.bytes().rev().take_while(|b| b.is_ascii_digit()).count();
    (&v[..digits], v[digits..].parse().unwrap_or(0))
}

#[repr(C)]
struct Object {
    vtable: *const Fp,
}

static OBJECTS: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The interface object for a version string (built once, kept forever).
pub fn get(version: &str) -> *mut c_void {
    let mut objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&p) = objects.get(version) {
        return p as *mut c_void;
    }
    #[cfg(not(all(windows, target_arch = "x86")))]
    let slots: Vec<Fp> = match target_layout(version) {
        Some((kind, methods)) => {
            crate::log!("interface {version} ({kind}, {} methods)", methods.len());
            methods.iter().map(|m| versioned(version, kind, m)).map(|m| crate::ifaces::imp(kind, m).unwrap_or_else(|| stub(kind, m))).collect()
        }
        None => {
            crate::log!("interface {version}: unknown");
            return std::ptr::null_mut();
        }
    };
    #[cfg(all(windows, target_arch = "x86"))]
    let slots: Vec<Fp> = match layout32(version) {
        Some((kind, methods)) => {
            crate::log!("interface {version} ({kind}, {} methods, 32-bit)", methods.len());
            let targets: Vec<(Fp, u16, Option<u32>)> = methods
                .iter()
                .map(|&(m, bytes)| (versioned(version, kind, m), bytes))
                .map(|(m, bytes)| match bytes {
                    UNKNOWN => (zero as Fp, 0, None),
                    b => match crate::ifaces::imp(kind, m) {
                        Some(f) => (f, b, crate::trace::call_id(kind, m)),
                        None => (stub(kind, m), b, None),
                    },
                })
                .collect();
            x86::trampolines(&targets)
        }
        None => {
            crate::log!("interface {version}: unknown");
            return std::ptr::null_mut();
        }
    };
    // Spare zero slots after the known ones, for methods a newer SDK appended.
    let mut slots = slots;
    #[cfg(not(all(windows, target_arch = "x86")))]
    slots.extend(std::iter::repeat_n(zero as Fp, 64));
    #[cfg(all(windows, target_arch = "x86"))]
    slots.extend(x86::trampolines(&[(zero as Fp, 0, None); 64]));
    let vtable = Box::leak(slots.into_boxed_slice()).as_ptr();
    let obj = Box::leak(Box::new(Object { vtable })) as *mut Object as usize;
    objects.insert(version.to_string(), obj);
    obj as *mut c_void
}

/// Methods returning a struct by value. On MSVC (Windows) every class return
/// uses a hidden return pointer right after `this`; on Unix (SysV AMD64 /
/// AAPCS64) small structs return in registers and large structs (> 16B) use
/// the platform ABI's indirect return register (`RDI` / `X8`). Size in bytes.
fn struct_return(kind: &str, name: &str) -> Option<usize> {
    Some(match (kind, name) {
        (_, "GetSteamID" | "GetAppOwner" | "GetFriendByIndex" | "GetClanByIndex" | "GetFriendFromSourceByIndex" | "GetClanOwner"
        | "GetClanOfficerByIndex" | "GetCoplayFriend" | "GetChatMemberByIndex" | "GetLobbyByIndex" | "GetLobbyMemberByIndex"
        | "GetLobbyOwner" | "GetSessionSteamID" | "CreateUnauthenticatedUserConnection") => 8,
        ("ISteamGameServer", "GetPublicIP") => 20,
        ("ISteamInput" | "ISteamController", "GetDigitalActionData") => 2,
        ("ISteamInput" | "ISteamController", "GetAnalogActionData") => 16,
        ("ISteamInput" | "ISteamController", "GetMotionData") => 40,
        _ => return None,
    })
}

fn stub(kind: &str, name: &str) -> Fp {
    #[cfg(windows)]
    match struct_return(kind, name) {
        Some(2) => return sret::<2> as Fp,
        Some(8) => return sret::<8> as Fp,
        Some(16) => return sret::<16> as Fp,
        Some(20) => return sret::<20> as Fp,
        Some(40) => return sret::<40> as Fp,
        _ => {}
    }
    #[cfg(unix)]
    match struct_return(kind, name) {
        Some(2) => return sret_digital as Fp,
        Some(8) => return sret_steam_id as Fp,
        Some(16) => return sret_analog as Fp,
        Some(20) => return sret_ip as Fp,
        Some(40) => return sret_motion as Fp,
        _ => {}
    }
    // Plain zero, traced by name when the log is on.
    crate::trace::stub(kind, name).unwrap_or(zero as Fp)
}

/// Returns 0 in every register a caller could read the result from.
pub extern "C" fn zero() -> usize {
    0
}

#[cfg(windows)]
extern "C" fn sret<const N: usize>(_this: *mut c_void, ret: *mut u8) -> *mut u8 {
    if !ret.is_null() {
        unsafe { std::ptr::write_bytes(ret, 0, N) };
    }
    ret
}

#[cfg(unix)]
extern "C" fn sret_digital(_this: *mut c_void) -> DigitalActionData {
    DigitalActionData::default()
}

#[cfg(unix)]
extern "C" fn sret_steam_id(_this: *mut c_void) -> CSteamID {
    CSteamID(0)
}

#[cfg(unix)]
extern "C" fn sret_analog(_this: *mut c_void) -> AnalogActionData {
    AnalogActionData::default()
}

#[cfg(unix)]
extern "C" fn sret_ip(_this: *mut c_void) -> SteamIpAddress {
    SteamIpAddress([0; 20])
}

#[cfg(unix)]
extern "C" fn sret_motion(_this: *mut c_void) -> MotionData {
    MotionData([0.0; 10])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_layouts() {
        let (kind, m) = layout("SteamUser023").unwrap();
        assert_eq!(kind, "ISteamUser");
        assert_eq!(m[2], "GetSteamID");
        // MSVC puts overloads in reverse order.
        let (_, m) = layout("STEAMUSERSTATS_INTERFACE_VERSION013").unwrap();
        assert_eq!(&m[..2], &["GetStatFloat", "GetStatInt32"]);
        // Unknown versions fall back to a neighbour of the same interface.
        assert_eq!(layout("SteamUser020").unwrap().1[2], "GetSteamID");
        assert_eq!(layout("SteamFriends015").unwrap().0, "ISteamFriends");
        assert_eq!(layout("SteamClient017").unwrap().1.len(), CLIENT017.len());
        assert!(layout("NotAnInterface001").is_none());
    }

    #[test]
    fn layouts_32bit() {
        // From 32-bit steam_api.dll thunks: hidden return pointer counted.
        let (kind, m) = layout32("SteamUser021").unwrap();
        assert_eq!(kind, "ISteamUser");
        assert_eq!(m[2], ("GetSteamID", 4));
        let (_, m) = layout32("SteamNetworking006").unwrap();
        assert_eq!(m[0], ("SendP2PPacket", 24));
        let (_, m) = layout32("SteamMatchMaking009").unwrap();
        assert!(m.contains(&("GetLobbyMemberByIndex", 16)));
        // A version only the 64-bit tables have: sizes by method name.
        let (_, m) = layout32("SteamUser023").unwrap();
        assert_eq!(m[1], ("BLoggedOn", 0));
        for (v, _, methods) in crate::tables32::LAYOUTS32 {
            assert!(methods.iter().all(|(_, b)| b % 4 == 0 && *b < 256), "{v}");
        }
        assert_eq!(layout32("SteamClient017").unwrap().1[9], ("GetISteamUtils", 8));
        // Every ISteamClient017 slot needs its real size: a 32-bit stub that
        // pops the wrong number of bytes breaks the game's stack (Human Fall
        // Flat crashed asking for GetISteamUnifiedMessages, slot 24).
        let (_, m) = layout32("SteamClient017").unwrap();
        for (i, (name, bytes)) in m.iter().enumerate() {
            assert!(*bytes != UNKNOWN, "SteamClient017 slot {i} ({name:?}) has no size");
        }
        assert_eq!(m[24], ("GetISteamUnifiedMessages", 12));
        // Old versions have their own exact layouts (not a newer one's).
        let (_, m) = layout32("SteamUser019").unwrap();
        assert_eq!(m[2], ("GetSteamID", 4));
        let (_, m) = layout32("SteamController005").unwrap();
        assert_eq!(m[12], ("GetAnalogActionData", 20));
        let (_, m) = layout32("STEAMUSERSTATS_INTERFACE_VERSION011").unwrap();
        assert_eq!(&m[1..3], &[("GetStatFloat", 8), ("GetStatInt32", 8)]);
        // A struct return counts its hidden pointer once: GetMotionData(u64).
        let (_, m) = layout32("SteamController005").unwrap();
        assert_eq!(m[21], ("GetMotionData", 12));
        let (_, m) = layout32("SteamGameServer013").unwrap();
        assert_eq!(m[0], ("InitGameServer", 24));
        assert_eq!(m[36], ("GetPublicIP", 4));
        // Every slot of every version has a name and a known size.
        for (v, _, methods) in crate::tables32::LAYOUTS32 {
            assert!(methods.iter().all(|(n, b)| !n.is_empty() && *b != UNKNOWN), "{v}");
        }
    }

    #[test]
    fn old_versions_have_their_own_layout() {
        // 64-bit games on old SDKs get their exact version, not a neighbour's.
        assert_eq!(layout("SteamUser019").unwrap().1.len(), 29);
        assert_eq!(layout("SteamFriends015").unwrap().1.len(), 72);
        assert_eq!(layout("STEAMUGC_INTERFACE_VERSION010").unwrap().1[1], "CreateQueryAllUGCRequestPage");
        // Slots the first tables had wrong.
        assert_eq!(layout("SteamInput006").unwrap().1[31], "TriggerVibrationExtended");
        assert_eq!(layout("STEAMHTMLSURFACE_INTERFACE_VERSION_005").unwrap().1[27], "Find");
        // Both bitnesses list the same methods in the same slots.
        for (v, _, names) in LAYOUTS {
            if let Some((_, _, m32)) = crate::tables32::LAYOUTS32.iter().find(|(x, _, _)| x == v) {
                assert_eq!(names.to_vec(), m32.iter().map(|(n, _)| *n).collect::<Vec<_>>(), "{v}");
            }
        }
    }

    #[test]
    fn every_layout_slot_resolves() {
        for (v, kind, methods) in LAYOUTS {
            assert!(!methods.is_empty(), "{v}");
            for m in *methods {
                let _ = crate::ifaces::imp(kind, m).unwrap_or_else(|| stub(kind, m));
            }
        }
    }

    #[test]
    fn itanium_transform_reverses_overloads_and_expands_destructors() {
        // ISteamUserStats: all overload pairs reversed to header declaration order.
        let (_, msvc_stats) = layout("STEAMUSERSTATS_INTERFACE_VERSION013").unwrap();
        let it_stats = itanium_methods(msvc_stats);
        assert_eq!(&it_stats[0..4], &["GetStatInt32", "GetStatFloat", "SetStatInt32", "SetStatFloat"]);
        let idx = |name: &str| it_stats.iter().position(|&m| m == name).unwrap();
        assert_eq!(idx("GetUserStatInt32") + 1, idx("GetUserStatFloat"));
        assert_eq!(idx("GetGlobalStatInt64") + 1, idx("GetGlobalStatDouble"));
        assert_eq!(idx("GetGlobalStatHistoryInt64") + 1, idx("GetGlobalStatHistoryDouble"));
        assert_eq!(idx("GetAchievementProgressLimitsInt32") + 1, idx("GetAchievementProgressLimitsFloat"));

        // ISteamGameServerStats: GetUserStat + SetUserStat reversed.
        let (_, msvc_gs_stats) = layout("SteamGameServerStats001").unwrap();
        let it_gs_stats = itanium_methods(msvc_gs_stats);
        let gs_idx = |name: &str| it_gs_stats.iter().position(|&m| m == name).unwrap();
        assert_eq!(gs_idx("GetUserStatInt32") + 1, gs_idx("GetUserStatFloat"));
        assert_eq!(gs_idx("SetUserStatInt32") + 1, gs_idx("SetUserStatFloat"));

        // ISteamInventory: 4-way SetProperty overload run reversed to String, Bool, Int64, Float.
        for ver in ["STEAMINVENTORY_INTERFACE_V002", "STEAMINVENTORY_INTERFACE_V003"] {
            let (_, msvc_inv) = layout(ver).unwrap();
            let it_inv = itanium_methods(msvc_inv);
            let pos = it_inv.iter().position(|&m| m == "SetPropertyString").unwrap();
            assert_eq!(
                &it_inv[pos..pos + 4],
                &["SetPropertyString", "SetPropertyBool", "SetPropertyInt64", "SetPropertyFloat"],
                "{ver}"
            );
        }

        // ISteamUGC: CreateQueryAllUGCRequestPage before CreateQueryAllUGCRequestCursor.
        let (_, msvc_ugc) = layout("STEAMUGC_INTERFACE_VERSION021").unwrap();
        let it_ugc = itanium_methods(msvc_ugc);
        assert_eq!(&it_ugc[1..3], &["CreateQueryAllUGCRequestPage", "CreateQueryAllUGCRequestCursor"]);

        // ISteamHTMLSurface: DestructISteamHTMLSurface expanded to D1 + D0 so Init is at slot 2.
        for ver in [
            "STEAMHTMLSURFACE_INTERFACE_VERSION_002",
            "STEAMHTMLSURFACE_INTERFACE_VERSION_003",
            "STEAMHTMLSURFACE_INTERFACE_VERSION_004",
            "STEAMHTMLSURFACE_INTERFACE_VERSION_005",
        ] {
            let (_, msvc_html) = layout(ver).unwrap();
            let it_html = itanium_methods(msvc_html);
            assert_eq!(it_html.len(), msvc_html.len() + 1, "{ver}");
            assert_eq!(
                &it_html[0..3],
                &["DestructISteamHTMLSurface", "DestructISteamHTMLSurface", "Init"],
                "{ver}"
            );
        }

        // Old layouts with "destructor" slot (tables_old.rs) also expand to D1 + D0.
        let (_, msvc_html1) = layout("STEAMHTMLSURFACE_INTERFACE_VERSION_001").unwrap();
        let it_html1 = itanium_methods(msvc_html1);
        assert_eq!(&it_html1[0..3], &["destructor", "destructor", "Init"]);
        let (_, msvc_sns6) = layout("SteamNetworkingSockets006").unwrap();
        let it_sns6 = itanium_methods(msvc_sns6);
        assert_eq!(it_sns6.len(), msvc_sns6.len() + 1);
        assert_eq!(&it_sns6[it_sns6.len() - 2..], &["destructor", "destructor"]);
    }

    #[test]
    fn target_layout_matches_platform_abi() {
        let (_, stats) = target_layout("STEAMUSERSTATS_INTERFACE_VERSION013").unwrap();
        let (_, inv) = target_layout("STEAMINVENTORY_INTERFACE_V003").unwrap();
        #[cfg(unix)]
        {
            assert_eq!(&stats[0..2], &["GetStatInt32", "GetStatFloat"]);
            assert_eq!(crate::slot_of("STEAMUSERSTATS_INTERFACE_VERSION013", "GetStatInt32"), Some(0));
            assert_eq!(crate::slot_of("STEAMUSERSTATS_INTERFACE_VERSION013", "GetStatFloat"), Some(1));
            assert_eq!(crate::slot_of("STEAMHTMLSURFACE_INTERFACE_VERSION_005", "Init"), Some(2));
            assert_eq!(crate::slot_of("STEAMHTMLSURFACE_INTERFACE_VERSION_001", "Init"), Some(2));
            let pos = inv.iter().position(|&m| m == "SetPropertyString").unwrap();
            assert_eq!(
                &inv[pos..pos + 4],
                &["SetPropertyString", "SetPropertyBool", "SetPropertyInt64", "SetPropertyFloat"]
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(&stats[0..2], &["GetStatFloat", "GetStatInt32"]);
            assert_eq!(crate::slot_of("STEAMUSERSTATS_INTERFACE_VERSION013", "GetStatFloat"), Some(0));
            assert_eq!(crate::slot_of("STEAMUSERSTATS_INTERFACE_VERSION013", "GetStatInt32"), Some(1));
            assert_eq!(crate::slot_of("STEAMHTMLSURFACE_INTERFACE_VERSION_005", "Init"), Some(1));
            assert_eq!(crate::slot_of("STEAMHTMLSURFACE_INTERFACE_VERSION_001", "Init"), Some(1));
            let pos = inv.iter().position(|&m| m == "SetPropertyFloat").unwrap();
            assert_eq!(
                &inv[pos..pos + 4],
                &["SetPropertyFloat", "SetPropertyInt64", "SetPropertyBool", "SetPropertyString"]
            );
        }
    }

    #[test]
    fn unix_by_value_return_struct_layouts() {
        use std::mem::{align_of, offset_of, size_of};

        assert_eq!(size_of::<DigitalActionData>(), 2);
        assert_eq!(align_of::<DigitalActionData>(), 1);
        assert_eq!(offset_of!(DigitalActionData, state), 0);
        assert_eq!(offset_of!(DigitalActionData, active), 1);
        let d = DigitalActionData { state: 1, active: 1 };
        assert_eq!((d.state, d.active), (1, 1));

        assert_eq!(size_of::<CSteamID>(), 8);
        assert_eq!(align_of::<CSteamID>(), 8);
        assert_eq!(CSteamID(76561198012345678).0, 76561198012345678);

        assert_eq!(size_of::<AnalogActionData>(), 16);
        assert_eq!(align_of::<AnalogActionData>(), 4);
        assert_eq!(offset_of!(AnalogActionData, mode), 0);
        assert_eq!(offset_of!(AnalogActionData, x), 4);
        assert_eq!(offset_of!(AnalogActionData, y), 8);
        assert_eq!(offset_of!(AnalogActionData, active), 12);
        assert_eq!(offset_of!(AnalogActionData, _pad), 13);
        let a = AnalogActionData { mode: 2, x: 0.5, y: -0.25, active: 1, _pad: [0; 3] };
        assert_eq!((a.mode, a.x, a.y, a.active, a._pad), (2, 0.5, -0.25, 1, [0; 3]));

        assert_eq!(size_of::<SteamIpAddress>(), 20);
        assert_eq!(align_of::<SteamIpAddress>(), 1);
        assert_eq!(SteamIpAddress([7; 20]).0[0], 7);

        assert_eq!(size_of::<MotionData>(), 40);
        assert_eq!(align_of::<MotionData>(), 4);
        assert_eq!(MotionData([1.0; 10]).0[3], 1.0);
    }

    #[test]
    fn steam_user_023_get_steam_id_round_trip() {
        let _guard = crate::state::TEST_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const EXPECTED_ID: u64 = 76561198012345678;

        struct RestoreSession(Option<crate::protocol::Session>);
        impl Drop for RestoreSession {
            fn drop(&mut self) {
                crate::state::lock().session = self.0.take();
            }
        }
        let prev = crate::state::lock().session.replace(crate::protocol::Session {
            steam_id: EXPECTED_ID,
            ..Default::default()
        });
        let _restore = RestoreSession(prev);

        let obj = get("SteamUser023");
        assert!(!obj.is_null());
        let slot = crate::slot_of("SteamUser023", "GetSteamID").unwrap();
        assert_eq!(slot, 2);
        let vtable = unsafe { (*(obj as *const Object)).vtable };
        let fp = unsafe { *vtable.add(slot) };

        #[cfg(unix)]
        {
            type GetSteamIdFn = unsafe extern "C" fn(*mut c_void) -> CSteamID;
            let f: GetSteamIdFn = unsafe { std::mem::transmute(fp) };
            assert_eq!(unsafe { f(obj) }, CSteamID(EXPECTED_ID));
        }
        #[cfg(all(windows, not(target_arch = "x86")))]
        {
            type GetSteamIdFn = unsafe extern "C" fn(*mut c_void, *mut u64) -> *mut u64;
            let f: GetSteamIdFn = unsafe { std::mem::transmute(fp) };
            let mut out = 0u64;
            let ret = unsafe { f(obj, &mut out) };
            assert_eq!(ret, &mut out as *mut u64);
            assert_eq!(out, EXPECTED_ID);
        }
        #[cfg(all(windows, target_arch = "x86"))]
        {
            type GetSteamIdFn = unsafe extern "thiscall" fn(*mut c_void, *mut u64) -> *mut u64;
            let f: GetSteamIdFn = unsafe { std::mem::transmute(fp) };
            let mut out = 0u64;
            let ret = unsafe { f(obj, &mut out) };
            assert_eq!(ret, &mut out as *mut u64);
            assert_eq!(out, EXPECTED_ID);
        }
    }
}
