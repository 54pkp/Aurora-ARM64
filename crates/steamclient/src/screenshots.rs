//! ISteamScreenshots: screenshots go into the player's Steam screenshot
//! library on this PC, where Steam keeps them
//! (`userdata/<account>/760/remote/<app>/screenshots/`, with thumbnails),
//! so Steam's client shows them and can upload them later.
//!
//! TriggerScreenshot asks the game (ScreenshotRequested) when it hooked
//! screenshots, else captures the game's window from the screen. Uploading
//! to the Steam Cloud screenshot library is left to Steam's client.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::ifaces::{This, slice, text};
use crate::state::{Bytes, lock};
use crate::vt::Fp;
use std::cell::Cell;
use std::ffi::c_char;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const READY: i32 = 2301;
const REQUESTED: i32 = 2302;
const OK: i32 = 1;
const FAIL: i32 = 2;
const INVALID: u32 = 0;
const THUMB_WIDTH: u32 = 200;

static HOOKED: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU32 = AtomicU32::new(1);

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    match name {
        "WriteScreenshot" => f!(write),
        "AddScreenshotToLibrary" => f!(add),
        "AddVRScreenshotToLibrary" => f!(add_vr),
        "TriggerScreenshot" => f!(trigger),
        "HookScreenshots" => f!(hook),
        "IsScreenshotsHooked" => f!(hooked),
        "SetLocation" | "TagUser" | "TagPublishedFile" => f!(tag),
        _ => None,
    }
}

/// Capture the requesting login and game before decode or asynchronous capture.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SaveScope {
    identity: (u32, u64, u64),
    folder: PathBuf,
}

impl SaveScope {
    fn from_parts(identity: (u32, u64, u64), root: &Path) -> Option<Self> {
        let (app, owner, epoch) = identity;
        let account = owner as u32;
        if app == 0 || account == 0 || epoch == 0 || !root.is_absolute() { return None; }
        let folder = root.join("userdata").join(account.to_string()).join("760")
            .join("remote").join(app.to_string()).join("screenshots");
        Some(Self { identity, folder })
    }

    fn from_global(g: &crate::state::Global) -> Option<Self> {
        let root = Path::new(&g.session.as_ref()?.steam_root);
        Self::from_parts(g.stats_scope()?, root)
    }

    fn matches(&self, g: &crate::state::Global) -> bool {
        Self::from_global(g).as_ref() == Some(self)
    }
}

fn save_scope() -> Option<SaveScope> {
    SaveScope::from_global(&lock())
}

/// A new file name like Steam's: `YYYYMMDDHHMMSS_N.jpg`.
#[cfg(windows)]
type Reserved = (PathBuf, std::fs::File, PathBuf, std::fs::File);

fn screenshot_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil date from days since 1970 (Howard Hinnant's algorithm), UTC.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}{m:02}{d:02}{:02}{:02}{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

#[cfg(windows)]
fn reserve_pair(dir: &Path, stamp: &str) -> std::io::Result<Reserved> {
    for n in 1..=4096 {
        let path = dir.join(format!("{stamp}_{n}.jpg"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                let thumb = dir.join("thumbnails").join(format!("{stamp}_{n}.jpg"));
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&thumb) {
                    Ok(tf) => return Ok((path, file, thumb, tf)),
                    Err(e) => {
                        discard_reserved_file(&file, &path)?;
                        drop(file);
                        if e.kind() != std::io::ErrorKind::AlreadyExists { return Err(e); }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "screenshot names exhausted for this second"))
}

fn rgb_size(width: u32, height: u32) -> Option<usize> {
    // Bound both codec dimensions and the allocation before crossing the FFI
    // boundary. Ordinary 8K RGB is within this budget.
    if width == 0 || height == 0 || width > 16384 || height > 16384 { return None; }
    let pixels = u64::from(width) * u64::from(height);
    (pixels <= 64 * 1024 * 1024).then(|| (pixels * 3) as usize)
}

/// Save an RGB image (and its thumbnail) into the library.
fn save_rgb(scope: &SaveScope, rgb: Vec<u8>, width: u32, height: u32) -> Result<PathBuf, String> {
    if !scope.matches(&lock()) {
        return Err("screenshot request session changed".into());
    }
    // An already authorized write may complete on its original disk path;
    // never resolve the destination from the later account/game.
    save_in(&scope.folder, rgb, width, height)
}

fn reserved_file_matches(file: &std::fs::File, path: &Path, require_nonempty: bool) -> bool {
    let (Ok(open), Ok(named)) = (file.metadata(), std::fs::symlink_metadata(path)) else { return false };
    if !open.is_file() || !named.is_file() || (require_nonempty && open.len() == 0) || open.len() != named.len()
        || open.modified().ok().is_none() || open.modified().ok() != named.modified().ok()
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        open.dev() == named.dev() && open.ino() == named.ino()
            && open.ctime() == named.ctime() && open.ctime_nsec() == named.ctime_nsec()
    }
    #[cfg(not(unix))]
    {
        open.created().ok().is_some() && open.created().ok() == named.created().ok()
    }
}

fn saved_file_matches(file: &std::fs::File, path: &Path) -> bool {
    reserved_file_matches(file, path, true)
}

/// Roll back only a still-owned reservation, including a zero-length file.
/// Windows deletes by the extant file handle, never by resolving a name a
/// second time after closing the original. A replacement must be left alone.
#[cfg(windows)]
fn discard_reserved_file(file: &std::fs::File, path: &Path) -> std::io::Result<()> {
    if !reserved_file_matches(file, path, false) {
        return Err(std::io::Error::other("screenshot reservation identity changed"));
    }
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReOpenFile(original: *mut c_void, access: u32, share: u32, flags: u32) -> *mut c_void;
        fn SetFileInformationByHandle(handle: *mut c_void, class: i32, value: *mut c_void, len: u32) -> i32;
    }
    const DELETE: u32 = 0x0001_0000;
    const SHARE_READ_WRITE_DELETE: u32 = 7;
    const FILE_DISPOSITION_INFO: i32 = 4;
    // Ask for DELETE only during rollback; don't add rights required for
    // a successful capture. ReOpenFile refers to the original handle.
    let handle = unsafe { ReOpenFile(file.as_raw_handle(), DELETE, SHARE_READ_WRITE_DELETE, 0) };
    if handle as isize == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let rollback = unsafe { std::fs::File::from_raw_handle(handle) };
    let mut delete = 1u8; // SDK FILE_DISPOSITION_INFO contains BOOLEAN.
    if unsafe { SetFileInformationByHandle(rollback.as_raw_handle(), FILE_DISPOSITION_INFO,
        (&mut delete as *mut u8).cast(), 1) } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn save_in(dir: &Path, rgb: Vec<u8>, width: u32, height: u32) -> Result<PathBuf, String> {
    if rgb_size(width, height) != Some(rgb.len()) { return Err("bad screenshot dimensions or RGB length".into()); }
    let img = image::RgbImage::from_raw(width, height, rgb).ok_or("bad image size")?;
    std::fs::create_dir_all(dir.join("thumbnails")).map_err(|e| e.to_string())?;
    write_named_pair(dir, &screenshot_stamp(), |file, thumb_file| img.write_to(file, image::ImageFormat::Jpeg).and_then(|()| {
        let th = THUMB_WIDTH.min(width);
        let thumb = image::imageops::thumbnail(&img, th, (height as u64 * th as u64 / width as u64).max(1) as u32);
        thumb.write_to(thumb_file, image::ImageFormat::Jpeg)
    }))
}

#[cfg(windows)]
type ShotWriter = std::fs::File;
#[cfg(not(windows))]
type ShotWriter = std::io::Cursor<Vec<u8>>;

fn write_named_pair(dir: &Path, stamp: &str,
    write: impl FnOnce(&mut ShotWriter, &mut ShotWriter) -> image::ImageResult<()>) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let pair = reserve_pair(dir, stamp).map_err(|e| e.to_string())?;
        write_reserved_pair(pair, write)
    }
    #[cfg(not(windows))]
    {
        write_staged_pair(dir, stamp, write)
    }
}

// There is no portable, identity-conditional unlink. Encode both bounded images
// privately; never delete or overwrite a public filename to roll back an error.
#[cfg(any(not(windows), test))]
fn write_staged_pair(dir: &Path, stamp: &str,
    write: impl FnOnce(&mut std::io::Cursor<Vec<u8>>, &mut std::io::Cursor<Vec<u8>>) -> image::ImageResult<()>,
) -> Result<PathBuf, String> {
    use std::io::Cursor;

    let (mut encoded, mut small) = (Cursor::new(Vec::new()), Cursor::new(Vec::new()));
    write(&mut encoded, &mut small).map_err(|e| e.to_string())?;
    if encoded.get_ref().is_empty() || small.get_ref().is_empty() {
        return Err("screenshot encoder produced an empty output".into());
    }
    publish_staged_pair(dir, stamp, encoded.get_ref(), small.get_ref(), |p| {
        std::fs::OpenOptions::new().write(true).create_new(true).open(p)
    })
}

#[cfg(any(not(windows), test))]
fn publish_staged_pair(dir: &Path, stamp: &str, encoded: &[u8], small: &[u8],
    create_main: impl Fn(&Path) -> std::io::Result<std::fs::File>) -> Result<PathBuf, String> {
    use std::io::{ErrorKind, Write};

    for n in 1..=4096 {
        let leaf = format!("{stamp}_{n}.jpg");
        let path = dir.join(&leaf);
        let thumb = dir.join("thumbnails").join(&leaf);
        // Include dangling entries; create_new is still authoritative, even
        // if an unrelated writer chooses this name after the preflight.
        match std::fs::symlink_metadata(&path) {
            Ok(_) => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        let mut tf = match std::fs::OpenOptions::new().write(true).create_new(true).open(&thumb) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        };
        // Write and sync the thumbnail before exposing a main file. A final
        // destination I/O or identity error is not success. Leave any public
        // entries alone: neither unlink nor rename a possibly reused name.
        tf.write_all(small).and_then(|()| tf.sync_all()).map_err(|e| e.to_string())?;
        if !saved_file_matches(&tf, &thumb) {
            return Err("screenshot thumbnail identity could not be confirmed".into());
        }
        let mut file = create_main(&path).map_err(|e| e.to_string())?;
        file.write_all(encoded).and_then(|()| file.sync_all()).map_err(|e| e.to_string())?;
        if saved_file_matches(&file, &path) && saved_file_matches(&tf, &thumb) {
            return Ok(path);
        }
        return Err("screenshot output identity could not be confirmed".into());
    }
    Err("screenshot names exhausted for this second".into())
}

#[cfg(windows)]
fn write_reserved_pair((path, mut file, thumb_path, mut thumb_file): Reserved,
    write: impl FnOnce(&mut std::fs::File, &mut std::fs::File) -> image::ImageResult<()>) -> Result<PathBuf, String> {
    let result = write(&mut file, &mut thumb_file);
    let committed = result.is_ok() && file.sync_all().is_ok() && thumb_file.sync_all().is_ok()
        && saved_file_matches(&file, &path) && saved_file_matches(&thumb_file, &thumb_path);
    if let Err(err) = result {
        let _ = discard_reserved_file(&file, &path);
        let _ = discard_reserved_file(&thumb_file, &thumb_path);
        return Err(err.to_string());
    }
    drop((file, thumb_file));
    // Do not claim success for moved/replaced paths or an unsuccessful sync.
    // In that case leave the existing files alone, including a replacement.
    if !committed { return Err("screenshot output identity could not be confirmed".into()); }
    Ok(path)
}

/// ScreenshotReady_t: handle, EResult. Compare and post under one lock so
/// a delayed result cannot become a success or failure callback for a new game.
fn finish(scope: &SaveScope, r: Result<PathBuf, String>) -> u32 {
    let mut g = lock();
    if !scope.matches(&g) { return INVALID; }
    let (handle, result) = match r {
        Ok(_) => {
            let h = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
                |n| Some(n.wrapping_add(1).max(1))).expect("infallible handle update");
            crate::log!("screenshot saved");
            (h, OK)
        }
        Err(e) => {
            crate::log!("screenshot failed: {e}");
            (INVALID, FAIL)
        }
    };
    let mut b = Bytes::new(8);
    b.u32(0, handle).i32(4, result);
    g.post(READY, b.0);
    handle
}

extern "C" fn write(_t: This, rgb: *const u8, size: u32, width: i32, height: i32) -> u32 {
    let Some(scope) = save_scope() else { return INVALID };
    let (w, h) = (width.max(0) as u32, height.max(0) as u32);
    let Some(bytes) = rgb_size(w, h).filter(|n| !rgb.is_null() && *n <= size as usize) else {
        return finish(&scope, Err("bad screenshot dimensions or short RGB buffer".into()));
    };
    let data = slice(rgb, bytes).to_vec();
    finish(&scope, save_rgb(&scope, data, w, h))
}

/// Copy a file the game wrote (JPEG, or anything `image` reads) into the library.
fn add_file(scope: &SaveScope, file: &str, declared: Option<(u32, u32)>) -> Result<PathBuf, String> {
    use image::ImageDecoder;
    let reader = image::ImageReader::open(file).map_err(|e| e.to_string())?
        .with_guessed_format().map_err(|e| e.to_string())?;
    let decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (w, h) = decoder.dimensions();
    if rgb_size(w, h).is_none() || declared.is_some_and(|size| size != (w, h)) {
        return Err("invalid or mismatched screenshot dimensions".into());
    }
    let img = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?.to_rgb8();
    save_rgb(scope, img.into_raw(), w, h)
}

extern "C" fn add(_t: This, file: *const c_char, _thumbnail: *const c_char, w: i32, h: i32) -> u32 {
    let Some(scope) = save_scope() else { return INVALID };
    let (w, h) = (w.max(0) as u32, h.max(0) as u32);
    if rgb_size(w, h).is_none() { return finish(&scope, Err("invalid declared screenshot dimensions".into())); }
    let f = unsafe { text(file) };
    finish(&scope, add_file(&scope, &f, Some((w, h))))
}

extern "C" fn add_vr(_t: This, _kind: i32, file: *const c_char, _vr_file: *const c_char) -> u32 {
    let Some(scope) = save_scope() else { return INVALID };
    let f = unsafe { text(file) };
    finish(&scope, add_file(&scope, &f, None))
}

// Carry one key press's route and requesting session across the two
// calls made by overlay::screenshot_key on the same thread. A hook toggle
// applies to the next press; a replacement session owns neither half.
enum KeyRoute {
    Renderer,
    Game(Option<SaveScope>),
}

thread_local! {
    static KEY_ROUTE: Cell<Option<KeyRoute>> = const { Cell::new(None) };
}

pub fn game_takes_them() -> bool {
    let hooked = HOOKED.load(Ordering::Acquire);
    let route = if hooked { KeyRoute::Game(save_scope()) } else { KeyRoute::Renderer };
    KEY_ROUTE.set(Some(route));
    hooked
}

fn consume_key_route<T>(slot: &Cell<Option<T>>, missing: impl FnOnce() -> T) -> T {
    slot.take().unwrap_or_else(missing)
}

fn post_key_request(scope: &SaveScope, g: &mut crate::state::Global) {
    if scope.matches(g) {
        g.post(REQUESTED, vec![0]);
    }
}

/// Only the matching second half of the admitted key press may notify a game.
pub fn requested_by_key() {
    if let KeyRoute::Game(Some(scope)) = KEY_ROUTE.with(|route| consume_key_route(route, || KeyRoute::Renderer)) {
        post_key_request(&scope, &mut lock());
    }
}

extern "C" fn trigger(_t: This) {
    let Some(scope) = save_scope() else { return };
    if HOOKED.load(Ordering::Acquire) {
        let mut g = lock();
        if scope.matches(&g) { g.post(REQUESTED, vec![0]); }
        return;
    }
    let worker = scope.clone();
    if std::thread::Builder::new().name("aurora-screenshot".into()).spawn(move || {
        if !worker.matches(&lock()) { return; }
        let r = capture::game_window().ok_or_else(|| "couldn't capture the game window".to_string())
            .and_then(|(rgb, w, h)| save_rgb(&worker, rgb, w, h));
        finish(&worker, r);
    }).is_err() { finish(&scope, Err("could not start screenshot capture".into())); }
}

extern "C" fn hook(_t: This, on: bool) {
    HOOKED.store(on, Ordering::Release);
}

extern "C" fn hooked(_t: This) -> bool {
    HOOKED.load(Ordering::Acquire)
}

/// Locations and tags only matter for the online library.
extern "C" fn tag(_t: This, handle: u32) -> bool {
    handle != INVALID
}

#[cfg(windows)]
mod capture {
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(f: extern "system" fn(*mut c_void, isize) -> i32, param: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        fn GetWindowRect(hwnd: *mut c_void, rect: *mut [i32; 4]) -> i32;
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, dc: *mut c_void) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(dc: *mut c_void) -> *mut c_void;
        fn CreateCompatibleBitmap(dc: *mut c_void, w: i32, h: i32) -> *mut c_void;
        fn SelectObject(dc: *mut c_void, obj: *mut c_void) -> *mut c_void;
        fn BitBlt(dst: *mut c_void, x: i32, y: i32, w: i32, h: i32, src: *mut c_void, sx: i32, sy: i32, rop: u32) -> i32;
        fn GetDIBits(dc: *mut c_void, bmp: *mut c_void, start: u32, lines: u32, bits: *mut c_void, info: *mut u8, usage: u32) -> i32;
        fn DeleteObject(obj: *mut c_void) -> i32;
        fn DeleteDC(dc: *mut c_void) -> i32;
    }

    /// The biggest visible window of this process.
    fn window() -> Option<(*mut c_void, [i32; 4])> {
        struct Best(*mut c_void, [i32; 4], i64);
        extern "system" fn each(hwnd: *mut c_void, param: isize) -> i32 {
            let best = unsafe { &mut *(param as *mut Best) };
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid == std::process::id() && unsafe { IsWindowVisible(hwnd) } != 0 {
                let mut r = [0i32; 4];
                if unsafe { GetWindowRect(hwnd, &mut r) } == 0 { return 1; }
                let (Some(w), Some(h)) = (r[2].checked_sub(r[0]), r[3].checked_sub(r[1])) else { return 1 };
                if w <= 0 || h <= 0 || super::rgb_size(w as u32, h as u32).is_none() { return 1; }
                let area = i64::from(w) * i64::from(h);
                if area > best.2 {
                    *best = Best(hwnd, r, area);
                }
            }
            1
        }
        let mut best = Best(std::ptr::null_mut(), [0; 4], 0);
        unsafe { EnumWindows(each, &mut best as *mut Best as isize) };
        (!best.0.is_null()).then_some((best.0, best.1))
    }

    /// The game window as it is on screen: (RGB, width, height).
    pub fn game_window() -> Option<(Vec<u8>, u32, u32)> {
        let (_, r) = window()?;
        let (w, h) = (r[2].checked_sub(r[0])?, r[3].checked_sub(r[1])?);
        let pixels = super::rgb_size(w.try_into().ok()?, h.try_into().ok()?)? / 3;
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            if screen.is_null() { return None; }
            let mem = CreateCompatibleDC(screen);
            if mem.is_null() { ReleaseDC(std::ptr::null_mut(), screen); return None; }
            let bmp = CreateCompatibleBitmap(screen, w, h);
            if bmp.is_null() {
                DeleteDC(mem);
                ReleaseDC(std::ptr::null_mut(), screen);
                return None;
            }
            let old = SelectObject(mem, bmp);
            if old.is_null() || old as isize == -1 {
                DeleteObject(bmp);
                DeleteDC(mem);
                ReleaseDC(std::ptr::null_mut(), screen);
                return None;
            }
            // SRCCOPY | CAPTUREBLT
            let ok = BitBlt(mem, 0, 0, w, h, screen, r[0], r[1], 0x00CC_0020 | 0x4000_0000) != 0;
            // BITMAPINFOHEADER: 32-bit top-down BGRA.
            let mut info = [0u8; 44];
            info[0..4].copy_from_slice(&40u32.to_le_bytes());
            info[4..8].copy_from_slice(&w.to_le_bytes());
            info[8..12].copy_from_slice(&(-h).to_le_bytes());
            info[12..14].copy_from_slice(&1u16.to_le_bytes());
            info[14..16].copy_from_slice(&32u16.to_le_bytes());
            let mut bgra = vec![0u8; pixels * 4];
            // GetDIBits requires the bitmap to be deselected from the DC.
            SelectObject(mem, old);
            let lines = if ok { GetDIBits(mem, bmp, 0, h as u32, bgra.as_mut_ptr().cast(), info.as_mut_ptr(), 0) } else { 0 };
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            if lines != h {
                return None;
            }
            let rgb = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            Some((rgb, w as u32, h as u32))
        }
    }
}

#[cfg(not(windows))]
mod capture {
    pub fn game_window() -> Option<(Vec<u8>, u32, u32)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w37_save_scope_binds_login_game_and_absolute_destination() {
        let root = if cfg!(windows) { Path::new("D:/fixture") } else { Path::new("/fixture") };
        let id = (42, 76561197960265729, 7);
        let original = SaveScope::from_parts(id, root).unwrap();
        assert!(original.folder.ends_with("userdata/1/760/remote/42/screenshots"));
        assert_ne!(Some(original.clone()), SaveScope::from_parts((43, id.1, id.2), root));
        assert_ne!(Some(original.clone()), SaveScope::from_parts((42, id.1 + 1, id.2), root));
        assert_ne!(Some(original.clone()), SaveScope::from_parts((42, id.1, id.2 + 1), root));
        assert_ne!(Some(original.clone()), SaveScope::from_parts(id, &root.join("other")));
        assert!(SaveScope::from_parts((0, id.1, id.2), root).is_none());
        assert!(SaveScope::from_parts((42, 0, id.2), root).is_none());
        assert!(SaveScope::from_parts((42, id.1, 0), root).is_none());
        assert!(SaveScope::from_parts(id, Path::new("relative")).is_none());

        let mut g = crate::state::Global::default();
        g.session = Some(crate::protocol::Session { app_id: id.0, steam_id: id.1,
            steam_root: root.to_string_lossy().into_owned(), ..Default::default() });
        g.stats.session_epoch = id.2;
        assert!(original.matches(&g));
        g.stats.session_epoch += 1;
        assert!(!original.matches(&g));
        g.stats.session_epoch = id.2;
        g.session.as_mut().unwrap().app_id = 99;
        assert!(!original.matches(&g));
        g.session = None;
        assert!(!original.matches(&g));
    }

    #[test]
    fn one_key_press_cannot_route_to_both_renderer_and_game() {
        let slot = Cell::new(Some(false)); // renderer chosen before the hook changed
        assert!(!consume_key_route(&slot, || true));
        slot.set(Some(true));
        assert!(consume_key_route(&slot, || false));
        assert!(slot.get().is_none());
    }

    #[test]
    fn w53_m47r_hooked_key_cannot_adopt_replacement_session_or_replay() {
        let root = if cfg!(windows) { Path::new("D:/fixture") } else { Path::new("/fixture") };
        let mut g = crate::state::Global::default();
        g.session = Some(crate::protocol::Session { app_id: 42, steam_id: 76561197960265729,
            steam_root: root.to_string_lossy().into_owned(), ..Default::default() });
        g.stats.session_epoch = 7;
        let stale = SaveScope::from_global(&g).unwrap();
        g.stats.session_epoch = 8;
        post_key_request(&stale, &mut g);
        assert!(g.queue.is_empty());

        let fresh = SaveScope::from_global(&g).unwrap();
        let route = Cell::new(Some(KeyRoute::Game(Some(fresh))));
        for _ in 0..2 {
            if let KeyRoute::Game(Some(scope)) = consume_key_route(&route, || KeyRoute::Renderer) {
                post_key_request(&scope, &mut g);
            }
        }
        assert_eq!(g.queue.pop_front(), Some((REQUESTED, vec![0])));
        assert!(g.queue.is_empty());
    }

    // Never acquire a previous run's directory. Cleanup is explicit and
    // nonrecursive, so unexpected contents (including after a panic) survive.
    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            Self::under(&std::env::temp_dir(), &format!("aurora-shots-{}", std::process::id())).unwrap()
        }

        fn under(parent: &Path, stem: &str) -> std::io::Result<Self> {
            for n in 0..1024 {
                let dir = parent.join(format!("{stem}-{n}"));
                #[cfg(unix)]
                let create = {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new().mode(0o700).create(&dir)
                };
                #[cfg(not(unix))]
                let create = std::fs::create_dir(&dir);
                match create {
                    Ok(()) => return Ok(Self(dir)),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no fresh screenshot fixture"))
        }

        fn thumbnails(&self) {
            std::fs::create_dir(self.0.join("thumbnails")).unwrap();
        }

        // Callers pass only the files they created, not a directory listing.
        fn clean(&self, files: &[PathBuf], thumbnails: bool) -> std::io::Result<()> {
            let sub = self.0.join("thumbnails");
            for file in files {
                if file.parent() != Some(self.0.as_path()) && file.parent() != Some(sub.as_path()) {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a fixture child"));
                }
                std::fs::remove_file(file)?;
            }
            if thumbnails { std::fs::remove_dir(sub)?; }
            std::fs::remove_dir(&self.0)
        }
    }

    fn write_new(p: &Path, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        std::fs::File::create_new(p)?.write_all(bytes)
    }

    fn synthetic_pair(dir: &Path, stamp: &str) -> Result<PathBuf, String> {
        use std::io::Write;
        let path = write_named_pair(dir, stamp, |main, thumb| {
            main.write_all(b"image")?;
            thumb.write_all(b"thumbnail")?;
            Ok(())
        })?;
        assert_eq!(std::fs::read(&path).unwrap(), b"image");
        assert_eq!(std::fs::read(thumb_path(dir, &path)).unwrap(), b"thumbnail");
        Ok(path)
    }

    fn thumb_path(dir: &Path, main: &Path) -> PathBuf {
        dir.join("thumbnails").join(main.file_name().unwrap())
    }

    #[test]
    fn concurrent_shots_in_one_second_reserve_distinct_main_and_thumbnail_pairs() {
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        let names = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8).map(|_| scope.spawn(|| {
                let main = synthetic_pair(dir, "fixed").unwrap();
                let thumb = thumb_path(dir, &main);
                assert_eq!(main.file_name(), thumb.file_name());
                assert!(main.is_file() && thumb.is_file());
                main
            })).collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect::<std::collections::HashSet<_>>()
        });
        assert_eq!(names.len(), 8);
        let files: Vec<_> = names.into_iter().flat_map(|m| [thumb_path(dir, &m), m]).collect();
        fx.clean(&files, true).unwrap();
    }

    #[test]
    fn malformed_rgb_is_rejected_before_creating_a_file() {
        assert_eq!(rgb_size(3840, 2160), Some(3840 * 2160 * 3));
        for (w, h) in [(0, 10), (1, 0), (u32::MAX, u32::MAX), (16384, 16384)] {
            assert!(rgb_size(w, h).is_none());
        }
        let fx = Fixture::new();
        let dir = fx.0.join("must-not-be-created");
        assert!(save_in(&dir, vec![0; 4], 1, 1).is_err());
        assert!(!dir.exists());
        fx.clean(&[], false).unwrap();
    }

    #[test]
    fn paired_reservations_preserve_orphan_thumbnails_and_report_failure() {
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        let orphan = dir.join("thumbnails/same_1.jpg");
        write_new(&orphan, b"keep").unwrap();
        let main = synthetic_pair(dir, "same").unwrap();
        let thumb = thumb_path(dir, &main);
        assert_eq!(main.file_name(), thumb.file_name());
        assert!(main.ends_with("same_2.jpg"));
        assert_eq!(std::fs::read(&orphan).unwrap(), b"keep");
        assert!(!dir.join("same_1.jpg").exists());
        assert!(save_in(&main, vec![0; 3], 1, 1).is_err());
        fx.clean(&[main, thumb, orphan], true).unwrap();
    }

    #[test]
    fn names_like_steam() {
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        let n = synthetic_pair(dir, &screenshot_stamp()).unwrap();
        let n2 = synthetic_pair(dir, &screenshot_stamp()).unwrap();
        assert_ne!(n2, n);
        let name = n.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("_1.jpg") && name.len() == "20261108142500_1.jpg".len(), "{name}");
        assert!(name.starts_with("20"));
        let p = save_in(dir, vec![200; 640 * 360 * 3], 640, 360).unwrap();
        assert_eq!(image::open(&p).unwrap().width(), 640);
        let thumb = image::open(thumb_path(dir, &p)).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (200, 112));
        fx.clean(&[thumb_path(dir, &n), n, thumb_path(dir, &n2), n2, thumb_path(dir, &p), p], true).unwrap();
    }

    #[test]
    fn m55o_failed_second_write_only_discards_own_pair() {
        use std::io::Write;
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        let old = dir.join("same_1.jpg");
        let old_thumb = thumb_path(dir, &old);
        write_new(&old, b"old main").unwrap();
        write_new(&old_thumb, b"old thumb").unwrap();
        assert!(write_named_pair(dir, "same", |main, _thumb| {
            #[cfg(windows)]
            assert!(dir.join("same_2.jpg").is_file());
            main.write_all(b"synthetic bytes")?;
            Err(std::io::Error::other("injected second file write error").into())
        }).is_err());
        assert!(!dir.join("same_2.jpg").exists());
        assert!(!dir.join("thumbnails/same_2.jpg").exists());
        assert_eq!(std::fs::read(&old).unwrap(), b"old main");
        assert_eq!(std::fs::read(&old_thumb).unwrap(), b"old thumb");
        let recovered = synthetic_pair(dir, "same").unwrap();
        assert!(recovered.ends_with("same_2.jpg"));
        fx.clean(&[old, old_thumb, thumb_path(dir, &recovered), recovered], true).unwrap();
    }

    #[test]
    fn m55o_failed_write_must_not_delete_replacement_pair() {
        use std::io::Write;
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        let main_path = dir.join("same_1.jpg");
        let thumb_path = dir.join("thumbnails/same_1.jpg");
        #[cfg(windows)]
        let moved_main = dir.join("moved-main");
        #[cfg(windows)]
        let moved_thumb = dir.join("moved-thumb");
        let result = write_named_pair(dir, "same", |main, _thumb| {
            main.write_all(b"synthetic")?;
            #[cfg(windows)]
            std::fs::rename(&main_path, &moved_main)?;
            #[cfg(windows)]
            std::fs::rename(&thumb_path, &moved_thumb)?;
            write_new(&main_path, b"replacement main")?;
            write_new(&thumb_path, b"replacement thumb")?;
            Err(std::io::Error::other("injected second write error").into())
        });
        assert!(result.is_err());
        // A path-based rollback after closing the original handles loses both.
        let actual_main = std::fs::read(&main_path).unwrap_or_default();
        let actual_thumb = std::fs::read(&thumb_path).unwrap_or_default();
        #[cfg(windows)]
        fx.clean(&[main_path, thumb_path, moved_main, moved_thumb], true).unwrap();
        #[cfg(not(windows))]
        fx.clean(&[main_path, thumb_path], true).unwrap();
        assert_eq!(actual_main, b"replacement main");
        assert_eq!(actual_thumb, b"replacement thumb");
    }

    #[test]
    fn m55o_empty_pair_cannot_report_success() {
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        assert!(write_named_pair(dir, "same", |_main, _thumb| Ok(())).is_err());
        #[cfg(windows)]
        fx.clean(&[dir.join("same_1.jpg"), dir.join("thumbnails/same_1.jpg")], true).unwrap();
        #[cfg(not(windows))]
        fx.clean(&[], true).unwrap();
    }

    #[test]
    fn m55o_second_reservation_error_and_recovery() {
        let fx = Fixture::new();
        let dir = &fx.0;
        let old = dir.join("same_1.jpg");
        write_new(&old, b"existing").unwrap();
        assert!(synthetic_pair(dir, "same").is_err()); // thumbnails directory absent
        assert!(!dir.join("same_2.jpg").exists());
        assert_eq!(std::fs::read(&old).unwrap(), b"existing");
        fx.thumbnails();
        let main = synthetic_pair(dir, "same").unwrap();
        let thumb = thumb_path(dir, &main);
        assert!(main.ends_with("same_2.jpg"));
        assert_eq!(main.file_name(), thumb.file_name());
        fx.clean(&[old, main, thumb], true).unwrap();
    }

    #[test]
    fn m55w_existing_fixture_and_unlisted_sentinel_survive() {
        let outer = Fixture::new();
        let previous = Fixture::under(&outer.0, "same").unwrap();
        assert!(previous.0.ends_with("same-0"));
        let retained = previous.0.join("sentinel");
        write_new(&retained, b"previous run").unwrap();
        let fresh = Fixture::under(&outer.0, "same").unwrap();
        assert!(fresh.0.ends_with("same-1"));
        let unexpected = fresh.0.join("unlisted");
        write_new(&unexpected, b"not on cleanup list").unwrap();
        assert!(fresh.clean(&[], false).is_err());
        assert_eq!(std::fs::read(&unexpected).unwrap(), b"not on cleanup list");
        fresh.clean(&[unexpected], false).unwrap();
        assert_eq!(std::fs::read(&retained).unwrap(), b"previous run");
        previous.clean(&[retained], false).unwrap();
        outer.clean(&[], false).unwrap();
    }

    #[test]
    fn m55w_private_encoding_precedes_publication_and_preserves_occupied_names() {
        use std::io::Write;
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        let existing = dir.join("thumbnails/same_1.jpg");
        write_new(&existing, b"original").unwrap();
        let absent = dir.join("same_1.jpg");
        let ok_main = dir.join("same_2.jpg");
        let ok_thumb = thumb_path(dir, &ok_main);
        let err = write_staged_pair(dir, "same", |main, _| {
            main.write_all(b"private bytes")?;
            assert!(!absent.exists() && !ok_main.exists() && !ok_thumb.exists());
            Err(std::io::Error::other("ordinary second encode failure").into())
        });
        assert!(err.is_err());
        assert!(!absent.exists() && !ok_main.exists() && !ok_thumb.exists());
        let output = write_staged_pair(dir, "same", |main, thumb| {
            main.write_all(b"new main")?;
            thumb.write_all(b"new thumb")?;
            Ok(())
        }).unwrap();
        assert_eq!(output, ok_main);
        assert_eq!(std::fs::read(&output).unwrap(), b"new main");
        assert_eq!(std::fs::read(&ok_thumb).unwrap(), b"new thumb");
        assert_eq!(std::fs::read(&existing).unwrap(), b"original");
        fx.clean(&[existing, ok_main, ok_thumb], true).unwrap();
    }
    #[test]
    fn m55w_publication_error_never_reclaims_a_public_name() {
        let fx = Fixture::new();
        let dir = &fx.0;
        fx.thumbnails();
        let main = dir.join("same_1.jpg");
        let thumb = thumb_path(dir, &main);
        let result = publish_staged_pair(dir, "same", b"main", b"finished thumb", |p| {
            assert_eq!(p, main);
            Err(std::io::Error::other("ordinary destination create failure"))
        });
        assert!(result.is_err());
        assert!(!main.exists());
        assert_eq!(std::fs::read(&thumb).unwrap(), b"finished thumb");
        fx.clean(&[thumb], true).unwrap();
    }

}
