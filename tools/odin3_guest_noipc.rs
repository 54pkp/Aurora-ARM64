//! Private Windows smoke process, built separately for each guest by
//! odin3-guest-source.py. Only the fixed sibling output of that build is used.
//! No game, steam_api library, session, IPC endpoint or registry setup.
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetModuleFileNameW(module: *mut c_void, buf: *mut u16, size: u32) -> u32;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

type Export = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> usize;
type ResultFn = unsafe extern "C" fn(i32, u64, *mut u8, i32, i32, *mut bool) -> bool;

fn main() {
    assert!(std::env::var_os("STEAMINRUST_IPC").is_none());
    assert!(std::env::var_os("STEAMINRUST_STEAMCLIENT_LOG").is_none());
    let exe = std::env::current_exe().unwrap();
    let name = if usize::BITS == 32 { "steamclient32.dll" } else { "steamclient64.dll" };
    let guest = exe.parent().unwrap().parent().unwrap().join("pair").join(name);
    let wide: Vec<_> = guest.as_os_str().encode_wide().chain([0]).collect();

    // SAFETY: only the reviewed standalone outputs are admitted by the parent.
    // Resolve dependencies in System32 only and confirm the loaded path.
    unsafe {
        let module = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x800);
        assert!(!module.is_null());
        let mut path = vec![0u16; 32768];
        let len = GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize;
        assert!(len > 0 && len < path.len());
        let actual = PathBuf::from(OsString::from_wide(&path[..len]));
        assert_eq!(actual.canonicalize().unwrap(), guest.canonicalize().unwrap());

        let symbol = |s: &[u8]| {
            let p = GetProcAddress(module, s.as_ptr());
            assert!(!p.is_null());
            p
        };
        symbol(b"Steam_BGetCallback\0");
        symbol(b"Steam_FreeLastCallback\0");
        // Match the eight-slot export and the separately typed u64 call in
        // crates/steamclient/src/lib.rs. No endpoint must yield Unavailable.
        let create: Export = std::mem::transmute(symbol(b"CreateInterface\0"));
        let result: ResultFn = std::mem::transmute(symbol(b"Steam_GetAPICallResult\0"));
        let mut error = 42i32;
        let version = c"SteamClient020".as_ptr() as usize;
        assert_eq!(create(version, (&raw mut error) as usize, 0, 0, 0, 0, 0, 0), 0);
        assert_eq!(error, 42);
        let mut bytes = [0xa5u8; 16];
        let mut failed = false;
        assert!(!result(0, 0x1234_5678_0000_0001, bytes.as_mut_ptr(), 16, 1101, &mut failed));
        assert_eq!(bytes, [0xa5; 16]);
        assert!(!failed);
    }
    println!("aurora-no-ipc-v1 {}", usize::BITS);
}
