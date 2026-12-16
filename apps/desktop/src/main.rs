// Hide the console window in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod autoscroll;
mod bigpicture;
mod builtin;
mod chrome;
mod demo;
mod friends_window;
mod image_cache;
mod sized_images;
mod ingame;
mod launch_popup;
mod links;
mod login;
mod offline_ui;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_controller;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_layer;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_resume;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_session;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_kwin;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_sway;
mod overlay;
mod shell;
mod taskbar;
mod theme_renderer;
#[cfg(target_os = "linux")]
mod hyprland;
mod tray;
#[cfg(target_os = "linux")]
mod tray_linux;
#[cfg_attr(all(target_os = "linux", target_arch = "aarch64"), path = "odin_updater.rs")]
mod updater;
#[cfg(target_os = "linux")]
mod wayland_activate;

fn main() -> eframe::Result {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if client::odin_uri::handle_invocation(std::env::args_os().skip(1), |notice| {
        let _ = links::forward_to_running(notice, None);
    }) {
        return Ok(());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--odin-menu-guard")) {
        if let Err(e) = bigpicture::odin::guard() {
            eprintln!("aurora-menu-input: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(result) = odin_sway::entrypoint() {
        if let Err(e) = result {
            eprintln!("aurora-sway: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(result) = odin_kwin::entrypoint() {
        if let Err(e) = result {
            eprintln!("aurora-kwin: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--odin-controller-guard")) {
        odin_controller::run();
        return Ok(());
    }
    if std::env::args().any(|arg| arg == "--adwaita-helper") {
        if let Err(error) = themes::adwaita::run_adwaita_helper() {
            eprintln!("Native Adwaita helper: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    tune_malloc();
    // Hold the private directory through GUI shutdown, including eframe's own saves.
    let preview = client::store::begin_demo_preview(std::env::args_os().skip(1))
        .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?
        .map(PreviewCleanup::new);
    if preview.is_some() {
        store::disable_for_preview().map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    }
    // A `steam://` link (or a plain second launch) goes to the running copy.
    let link = std::env::args().skip(1).find(|a| preview.is_none() && a.starts_with("steam://"));
    // `--separate` runs a second copy (for previews and testing).
    let separate = preview.is_some() || std::env::args().any(|a| a == "--separate");
    #[cfg(target_os = "linux")]
    let activation_token = std::env::var("XDG_ACTIVATION_TOKEN").ok();
    #[cfg(not(target_os = "linux"))]
    let activation_token: Option<String> = None;
    let request = link.as_deref().or_else(|| links::big_picture_request(std::env::args().skip(1))).unwrap_or("show");
    if !separate && links::forward_to_running(request, activation_token.as_deref()) {
        return Ok(());
    }
    // An update downloaded last time installs now, before the app opens.
    if !separate && updater::apply_pending_on_start() {
        return Ok(());
    }

    init_logging();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let _uri_session = if preview.is_none() && client::odin_uri::enabled() {
        match links::begin_game_uri_session() {
            Ok(session) => Some(session),
            Err(_) => {
                tracing::warn!("The experimental game link handler is unavailable.");
                None
            }
        }
    } else {
        None
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(i18n::BRAND)
            // Starts at sign-in size; the app resizes itself after sign-in.
            .with_inner_size([560.0, 400.0])
            // Our own title bar (see chrome.rs) instead of the Windows one.
            .with_decorations(false)
            .with_transparent(!cfg!(all(target_os = "linux", target_arch = "aarch64")) || std::env::var_os("AURORA_ODIN_SESSION").is_none())
            .with_icon(std::sync::Arc::new(ui::brand::window_icon(256))),
        // The app keeps the main window's geometry itself (app.rs): eframe's
        // copy would reopen the small sign-in window at the main size.
        persist_window: false,
        persistence_path: preview.as_ref().map(|dir| dir.path().join("preview.ron")),
        ..Default::default()
    };
    // "SteamInRust" names the settings folder (and Wayland app id): kept so
    // existing settings carry over to Aurora.
    ui::native::run("SteamInRust", options, Box::new(move |cc| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        odin_session::verify_window(cc)?;
        Ok(Box::new(app::SteamApp::new(cc, link)))
    }))
}

/// Keeps the offline preview directory alive until GUI shutdown and removes it
/// on normal exit (`Drop`) as well as Unix termination signals (`SIGTERM`,
/// `SIGINT`, `SIGHUP`) via an async-signal-safe self-pipe watcher thread.
struct PreviewCleanup {
    dir: Option<tempfile::TempDir>,
    #[cfg(unix)]
    signal_write_fd: Option<std::os::fd::RawFd>,
}

impl PreviewCleanup {
    fn new(dir: tempfile::TempDir) -> Self {
        #[cfg(unix)]
        let signal_write_fd = install_preview_signal_cleanup(dir.path().to_path_buf());
        Self {
            dir: Some(dir),
            #[cfg(unix)]
            signal_write_fd,
        }
    }

    fn path(&self) -> &std::path::Path {
        self.dir.as_ref().expect("preview directory still active").path()
    }
}

impl Drop for PreviewCleanup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(fd) = self.signal_write_fd.take() {
            PREVIEW_SIG_WRITE_FD.store(-1, std::sync::atomic::Ordering::Release);
            // SAFETY: `fd` is owned by this guard and closed at most once.
            unsafe {
                libc::close(fd);
            }
        }
        if let Some(dir) = self.dir.take() {
            let path = dir.path().to_path_buf();
            if dir.close().is_err() {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
}

#[cfg(unix)]
static PREVIEW_SIG_WRITE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[cfg(unix)]
extern "C" fn on_preview_termination_signal(sig: libc::c_int) {
    let fd = PREVIEW_SIG_WRITE_FD.load(std::sync::atomic::Ordering::Acquire);
    if fd >= 0 {
        let byte = sig as u8;
        // SAFETY: `write` is async-signal-safe per POSIX.1-2008.
        unsafe {
            let _ = libc::write(fd, &byte as *const u8 as *const libc::c_void, 1);
        }
    }
}

#[cfg(unix)]
fn install_preview_signal_cleanup(path: std::path::PathBuf) -> Option<std::os::fd::RawFd> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: valid 2-element array for pipe().
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // SAFETY: fcntl on newly created pipe descriptors.
    unsafe {
        let _ = libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let _ = libc::fcntl(write_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let flags = libc::fcntl(write_fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(write_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    PREVIEW_SIG_WRITE_FD.store(write_fd, std::sync::atomic::Ordering::Release);

    let spawn = std::thread::Builder::new().name("preview-cleanup".into()).spawn(move || {
        let mut sig_byte = 0u8;
        // SAFETY: `read_fd` is owned exclusively by this thread.
        let n = loop {
            let r = unsafe { libc::read(read_fd, &mut sig_byte as *mut u8 as *mut libc::c_void, 1) };
            if r < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break r;
        };
        unsafe {
            libc::close(read_fd);
        }
        if n == 1 {
            let _ = std::fs::remove_dir_all(&path);
            let sig = sig_byte as libc::c_int;
            // SAFETY: restore default disposition and re-raise so the parent
            // observes the true signal termination status.
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
                libc::_exit(128 + sig);
            }
        }
    });
    if spawn.is_err() {
        PREVIEW_SIG_WRITE_FD.store(-1, std::sync::atomic::Ordering::Release);
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        return None;
    }

    // SAFETY: installing a POSIX async-signal-safe handler for termination signals.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_preview_termination_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = libc::SA_RESETHAND;
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            let _ = libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
    Some(write_fd)
}

/// glibc's malloc raises its mmap threshold (up to 32 MiB) each time a big
/// buffer is freed. After a few decoded pictures (several MB each), they all
/// come from the heap, and the freed ones stay in the process, scattered:
/// opening games grew memory by ~100 MB this way. A fixed threshold keeps
/// big buffers in their own mappings, given back to the system when freed.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn tune_malloc() {
    // SAFETY: plain allocator settings, set before any other thread starts.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 128 * 1024);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn tune_malloc() {}

/// Give freed heap memory back to the system (the window just went to the tray).
pub fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only returns free pages; it's thread-safe.
    unsafe {
        libc::malloc_trim(0);
    }
}


/// Open `aurora.log` safely (0700 dir, 0600 file, never following symlinks).
fn open_log_file(dir: &std::path::Path) -> Option<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(dir).ok()?;
        let dm = std::fs::symlink_metadata(dir).ok()?;
        if dm.file_type().is_symlink() || !dm.is_dir() {
            return None;
        }
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let path = dir.join("aurora.log");
        let old = dir.join("aurora.old.log");
        if std::fs::symlink_metadata(&old).is_ok_and(|m| m.file_type().is_symlink()) {
            return None;
        }
        if let Ok(m) = std::fs::symlink_metadata(&path) {
            if m.file_type().is_symlink() {
                return None;
            }
            let _ = std::fs::rename(&path, &old);
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true).mode(0o600).custom_flags(libc::O_NOFOLLOW);
        let f = opts.open(&path).ok()?;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        Some(f)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join("aurora.log");
        let old = dir.join("aurora.old.log");
        if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_symlink()) {
            let _ = std::fs::rename(&path, &old);
        }
        std::fs::File::create(path).ok()
    }
}

/// Log to the terminal and to `aurora.log` in the settings folder (the
/// last run's log is kept as `aurora.old.log`). On Windows the app has no
/// console, so the file is the only log a player can send.
fn init_logging() {
    use tracing_subscriber::prelude::*;
    let filter = || tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,eframe=warn,egui_glow=warn".into());
    let dir = client::store::config_dir();
    let file = open_log_file(&dir);
    let to_file = file.map(|f| tracing_subscriber::fmt::layer().with_ansi(false).with_writer(std::sync::Mutex::new(f)).with_filter(filter()));
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_filter(filter())).with(to_file).init();
}

#[cfg(all(test, unix))]
mod log_tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn open_log_file_sets_0600_and_refuses_symlinks() {
        let base = std::env::temp_dir().join(format!("aurora-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("cfg");
        let f = super::open_log_file(&dir).expect("creates aurora.log");
        drop(f);
        let dmode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let fmode = std::fs::metadata(dir.join("aurora.log")).unwrap().permissions().mode() & 0o777;
        assert_eq!(dmode, 0o700);
        assert_eq!(fmode, 0o600);

        // Refuses symlink at aurora.log.
        std::fs::remove_file(dir.join("aurora.log")).unwrap();
        let outside = base.join("outside.txt");
        std::fs::write(&outside, b"keep").unwrap();
        symlink(&outside, dir.join("aurora.log")).unwrap();
        assert!(super::open_log_file(&dir).is_none());
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod preview_cleanup_tests {
    use super::PreviewCleanup;

    #[test]
    fn preview_cleanup_removes_populated_preview_dir_on_drop() {
        let dir = tempfile::Builder::new().prefix("aurora-preview-test-").tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let guard = PreviewCleanup::new(dir);
        assert_eq!(guard.path(), path.as_path());
        let nested = path.join("data");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(path.join("preview.ron"), b"()").unwrap();
        std::fs::write(nested.join("draft.txt"), b"draft").unwrap();
        assert!(path.is_dir());

        drop(guard);
        assert!(!path.exists(), "preview dir should be removed on drop");
    }
}
