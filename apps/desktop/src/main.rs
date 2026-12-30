// Hide the console window in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod perf_trace;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod qa_pass;
#[cfg(test)]
mod test_textures;
// eframe is a patched dependency. Run the same pure observer tests in the desktop harness.
#[cfg(all(test, any(target_os = "linux", target_os = "windows")))]
#[path = "../../../vendor/eframe/src/root_present_core.rs"]
mod qa_root_observer;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod qa_present;
mod autoscroll;
mod bigpicture;
mod builtin;
mod chrome;
mod demo;
mod friends_window;
mod image_cache;
mod local_art; // W10 H6 supplies the registered path-restricted loader.
mod sized_images;
mod ingame;
mod launch_popup;
mod lepton_repair;
mod links;
mod login;
mod offline_ui;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_controller;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_layer;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_resume;
#[cfg(any(all(test, any(target_os = "linux", windows)), all(target_os = "linux", target_arch = "aarch64")))]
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
    // First operation: consume inherited lifecycle metadata and restore
    // CLOEXEC, even for non-GUI helper entrypoints.
    let mut lifecycle = app::client_lifecycle::Controller::from_startup();
    // Read process arguments once so normal GUI launches avoid repeated OS argv
    // scans and UTF-8 panics on the critical path to first frame.
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(code) = lepton_repair::entry(&raw_args) {
        std::process::exit(code);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let _lepton_executable_lease = match lepton_repair::executable_lease(false) {
        Ok(lease) => Some(lease),
        // On filesystems without flock support the maintenance command itself
        // refuses; ordinary GUI/IPC startup must still work.
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP | libc::EROFS)) => {
            eprintln!("Lepton maintenance unavailable on this filesystem: {e}");
            None
        }
        Err(e) => {
            eprintln!("Aurora cannot enter startup while the executable lease is unavailable: {e}");
            std::process::exit(1);
        }
    };

    // Consume QA opt-ins at process entry. Helpers and launched games
    // must never inherit a request to open this process's private queues.
    let transfers = std::env::var_os("AURORA_QA_TRANSFER_DIR");
    let cloud = std::env::var_os("AURORA_QA_CLOUD_DIR");
    let private_play = std::env::var_os("AURORA_QA_PRIVATE_PLAY");
    let isolated = transfers.is_some() || cloud.is_some() || private_play.is_some();
    if isolated {
        if !cfg!(all(target_os = "linux", target_arch = "aarch64"))
            || transfers.is_some() == cloud.is_some() {
            return Err(qa_scope_error());
        }
        // SAFETY: startup is still single-threaded. No callbacks, workers
        // or other concurrent environment readers have been started.
        unsafe {
            std::env::remove_var("AURORA_QA_TRANSFER_DIR");
            std::env::remove_var("AURORA_QA_CLOUD_DIR");
            std::env::remove_var("AURORA_QA_PRIVATE_PLAY");
        }
        if std::env::var_os("AURORA_QA_TRANSFER_DIR").is_some()
            || std::env::var_os("AURORA_QA_CLOUD_DIR").is_some()
            || std::env::var_os("AURORA_QA_PRIVATE_PLAY").is_some() {
            return Err(qa_scope_error());
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(first) = raw_args.first().map(std::ffi::OsString::as_os_str) {
        if first.to_str().is_some_and(|s| s.starts_with("--odin-")) {
            if isolated && first != std::ffi::OsStr::new("--odin-default-zh-cn") {
                return Err(qa_scope_error());
            }
            if !isolated && client::odin_uri::handle_invocation(raw_args.iter().cloned(), |notice| {
                let _ = links::forward_to_running(notice, None);
            }) {
                return Ok(());
            }
            if first == std::ffi::OsStr::new("--odin-menu-guard") {
                if let Err(e) = bigpicture::odin::guard() {
                    eprintln!("aurora-menu-input: {e}");
                    std::process::exit(1);
                }
                return Ok(());
            }
            if let Some(result) = odin_sway::entrypoint() {
                if let Err(e) = result {
                    eprintln!("aurora-sway: {e}");
                    std::process::exit(1);
                }
                return Ok(());
            }
            if let Some(result) = odin_kwin::entrypoint() {
                if let Err(e) = result {
                    eprintln!("aurora-kwin: {e}");
                    std::process::exit(1);
                }
                return Ok(());
            }
            if first == std::ffi::OsStr::new("--odin-controller-guard") {
                odin_controller::run();
                return Ok(());
            }
            if first == std::ffi::OsStr::new("--odin-diag-bundle") {
                let out_path = raw_args.get(1).map(std::path::PathBuf::from);
                match updater::export_diagnostic_bundle(out_path.as_deref()) {
                    Ok(bundle_path) => {
                        println!("{}", bundle_path.display());
                        return Ok(());
                    }
                    Err(e) => {
                        eprintln!("aurora-diag-bundle: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }

    let flags = StartupFlags::parse(&raw_args);
    if flags.adwaita_helper {
        if isolated { return Err(qa_scope_error()); }
        if let Err(error) = themes::adwaita::run_adwaita_helper() {
            eprintln!("Native Adwaita helper: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    tune_malloc();
    // Hold the private directory through GUI shutdown, including eframe's own saves.
    let preview = client::store::begin_demo_preview(&raw_args)
        .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?
        .map(PreviewCleanup::new);
    if preview.is_some() {
        store::disable_for_preview().map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    }
    // Validate before single-instance forwarding, update checks or GUI startup.
    // Hold any private QA file through eframe's last autosave.
    let native_odin = cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && std::env::var_os("AURORA_ODIN_SESSION").as_deref() == Some(std::ffi::OsStr::new("1"));
    let qa_state = std::env::var_os("AURORA_QA_STATE_FILE");
    let persistence = NativePersistence::select(
        preview.as_ref().map(PreviewCleanup::path),
        std::env::var_os("AURORA_PERSISTENCE_PATH").as_deref(),
        native_odin && qa_state.as_ref().is_some_and(|p| !p.is_empty()),
    ).map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    // State observation by itself does not authorize a normal preference write.
    // Publish the same verified parent pin before either Settings or QAM can load.
    ACCESSIBILITY_ROOT
        .set(persistence.accessibility_root(native_odin && qa_state.is_some()))
        .map_err(|_| qa_scope_error())?;
    if isolated {
        let seed = match &persistence {
            #[cfg(target_os = "linux")]
            NativePersistence::OdinQa { file, .. } => Some(file),
            _ => None,
        };
        client::store::begin_qa_transfers(seed, transfers.as_deref(), cloud.as_deref(), private_play.as_deref())
            .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?;
    }
    // A validated QA queue belongs only to this process. Never dispatch
    // this start to a resident, unisolated instance or apply its updates.
    if preview.is_some() || isolated || raw_args.iter().any(|a| a == "--demo") {
        lifecycle = Default::default();
    }
    // A supervisor's own authenticated direct child is a new GUI generation,
    // never redirect its readiness or pending restart receipt to a resident.
    if let Some(request) = flags.primary_start_request(preview.is_some(), isolated)
        .filter(|_| !lifecycle.managed()) {
        // A `steam://` link (or a plain second launch) goes to the running copy.
        #[cfg(target_os = "linux")]
        let activation_token = std::env::var("XDG_ACTIVATION_TOKEN").ok();
        #[cfg(not(target_os = "linux"))]
        let activation_token: Option<String> = None;
        if links::forward_to_running(request, activation_token.as_deref()) {
            return Ok(());
        }
        // An update downloaded last time installs now, before the app opens.
        if updater::apply_pending_on_start() {
            return Ok(());
        }
    }
    // An isolated process must not accept an argv Steam URI even locally:
    // bypassing resident forwarding is not enough to prevent dispatch on login.
    let link = flags.startup_link(preview.is_some(), isolated);

    init_logging();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let _uri_session = if instance_links_allowed(preview.is_some(), isolated) && client::odin_uri::enabled() {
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

    let odin_session_env = cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && std::env::var_os("AURORA_ODIN_SESSION").is_some();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(i18n::BRAND)
        // Starts at sign-in size; the app resizes itself after sign-in.
        .with_inner_size([560.0, 400.0])
        // Our own title bar (see chrome.rs) instead of the Windows one.
        .with_decorations(false)
        .with_transparent(!odin_session_env);
    // Dedicated Odin Wayland sessions and standard Linux Wayland sessions do not
    // use client-supplied window icons (winit's Wayland backend ignores them in
    // favor of `.desktop` app-id lookup), so skip synchronous 256x256 resvg
    // rasterization on the critical path to first frame. On platforms that use a
    // window icon, read the cached RGBA buffer when available to avoid resvg.
    let wayland_display = std::env::var_os("WAYLAND_DISPLAY");
    let xdg_session_type = std::env::var("XDG_SESSION_TYPE").ok();
    if !should_skip_boot_window_icon(odin_session_env, wayland_display.as_deref(), xdg_session_type.as_deref()) {
        let icon_cache_path = preview
            .is_none()
            .then(|| image_cache::dir().with_file_name("window-icon-256.rgba"));
        let icon = load_or_rasterize_window_icon(256, icon_cache_path.as_deref());
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        // The app keeps the main window's geometry itself (app.rs): eframe's
        // copy would reopen the small sign-in window at the main size.
        persist_window: false,
        persistence_path: persistence.path(),
        ..Default::default()
    };
    // "SteamInRust" names the settings folder (and Wayland app id): kept so
    // existing settings carry over to Aurora.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let present_scope = qa_present::Run::for_session(
        isolated && client::store::qa_transfers_active(),
        std::env::var_os("AURORA_QA_PRESENT").as_deref(),
        options.run_and_return,
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let present = present_scope.as_ref();
    ui::native::run("SteamInRust", options, Box::new(move |cc| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            odin_session::verify_window(cc)?;
            if let Some(present) = present { present.install(cc); }
        }
        bigpicture::steam_ui::chrome::set_glow_backdrop_enabled(&cc.egui_ctx, cc.gl.as_deref());
        let mut app = app::SteamApp::new(cc, link);
        app.install_client_lifecycle(lifecycle);
        Ok(Box::new(app))
    }))
}

fn qa_scope_error() -> eframe::Error {
    eframe::Error::AppCreation(Box::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied)))
}

#[cfg(target_os = "linux")]
struct OdinQaAccessibilityRoot {
    directory: std::fs::File,
    named_path: std::path::PathBuf,
}

#[cfg(target_os = "linux")]
impl OdinQaAccessibilityRoot {
    fn directory(&self) -> std::io::Result<std::path::PathBuf> {
        use std::{fs, os::{fd::AsRawFd, unix::fs::MetadataExt}, path::PathBuf};
        let pinned = self.directory.metadata()?;
        let named = fs::symlink_metadata(&self.named_path)?;
        let fd = PathBuf::from(format!("/proc/self/fd/{}", self.directory.as_raw_fd()));
        // SAFETY: geteuid takes no arguments and has no error return.
        let uid = unsafe { libc::geteuid() };
        if !pinned.is_dir()
            || !named.is_dir()
            || pinned.uid() != uid
            || pinned.mode() & 0o7777 != 0o700
            || (pinned.dev(), pinned.ino()) != (named.dev(), named.ino())
            || fs::read_link(&fd)? != self.named_path
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        // A later rename cannot redirect this handle into a different directory.
        Ok(fd)
    }
}

enum AccessibilityRoot {
    Normal,
    QaUnavailable,
    #[cfg(target_os = "linux")]
    OdinQa(std::sync::Arc<OdinQaAccessibilityRoot>),
}

impl AccessibilityRoot {
    fn qa_directory(&self) -> std::io::Result<Option<std::path::PathBuf>> {
        match self {
            Self::Normal => Ok(None),
            Self::QaUnavailable => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "private Odin QA accessibility preferences are unavailable",
            )),
            #[cfg(target_os = "linux")]
            Self::OdinQa(root) => root.directory().map(Some),
        }
    }
}

static ACCESSIBILITY_ROOT: std::sync::OnceLock<AccessibilityRoot> = std::sync::OnceLock::new();

/// Only a normal or demo-preview launch can select its usual config directory.
/// A private scope that is unavailable or no longer valid returns an error.
fn qa_accessibility_directory() -> std::io::Result<Option<std::path::PathBuf>> {
    match ACCESSIBILITY_ROOT.get() {
        Some(root) => root.qa_directory(),
        #[cfg(test)]
        None => Ok(None), // isolated non-GUI unit-test entry points
        #[cfg(not(test))]
        None => Err(std::io::ErrorKind::PermissionDenied.into()),
    }
}

enum NativePersistence {
    Default,
    Preview(std::path::PathBuf),
    #[cfg(target_os = "linux")]
    OdinQa {
        file: std::fs::File,
        root: std::sync::Arc<OdinQaAccessibilityRoot>,
    },
}

impl NativePersistence {
    fn select(
        preview: Option<&std::path::Path>,
        requested: Option<&std::ffi::OsStr>,
        odin_qa: bool,
    ) -> std::io::Result<Self> {
        if let Some(dir) = preview {
            return Ok(Self::Preview(dir.join("preview.ron")));
        }
        let Some(raw) = requested else { return Ok(Self::Default) };
        let invalid = || std::io::Error::new(
            std::io::ErrorKind::PermissionDenied, "Invalid private Odin QA persistence target",
        );
        let id = raw.to_str().and_then(|p| p.strip_prefix("/tmp/agy-qa-"))
            .and_then(|p| p.strip_suffix("/qa-app.ron")).ok_or_else(invalid)?;
        if !odin_qa || id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) {
            return Err(invalid());
        }
        #[cfg(not(target_os = "linux"))]
        return Err(invalid());
        #[cfg(target_os = "linux")]
        {
            use std::{fs, os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}}};
            // Pin every component. The only accepted parent is a direct child of /tmp.
            // O_PATH checks type/owner before any regular I/O (e.g. never open a FIFO).
            let pin = |path: &str, directory: bool| {
                let flags = libc::O_PATH | libc::O_NOFOLLOW | if directory { libc::O_DIRECTORY } else { 0 };
                fs::OpenOptions::new().read(true).custom_flags(flags).open(path)
            };
            // SAFETY: geteuid takes no arguments and has no error return.
            let uid = unsafe { libc::geteuid() };
            let tmp = pin("/tmp", true)?;
            let dir = pin(&format!("/proc/self/fd/{}/agy-qa-{id}", tmp.as_raw_fd()), true)?;
            let meta = dir.metadata()?;
            if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
                return Err(invalid());
            }
            let file = pin(&format!("/proc/self/fd/{}/qa-app.ron", dir.as_raw_fd()), false)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o7777 != 0o600
                || meta.nlink() != 1 || meta.len() == 0 {
                return Err(invalid());
            }
            // Require the pre-seeded copy to be readable and writable without truncating it.
            let private = fs::OpenOptions::new().read(true).write(true)
                .open(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
            Ok(Self::OdinQa {
                file: private,
                root: std::sync::Arc::new(OdinQaAccessibilityRoot {
                    directory: dir,
                    named_path: std::path::Path::new("/tmp").join(format!("agy-qa-{id}")),
                }),
            })
        }
    }

    fn accessibility_root(&self, qa_requested: bool) -> AccessibilityRoot {
        match self {
            #[cfg(target_os = "linux")]
            Self::OdinQa { root, .. } => AccessibilityRoot::OdinQa(root.clone()),
            Self::Default if qa_requested => AccessibilityRoot::QaUnavailable,
            Self::Default | Self::Preview(_) => AccessibilityRoot::Normal,
        }
    }

    fn path(&self) -> Option<std::path::PathBuf> {
        match self {
            Self::Default => None,
            Self::Preview(path) => Some(path.clone()),
            // Vendored eframe uses File::open/create in place. Returning the pinned
            // inode prevents a later rename/symlink swap redirecting an autosave.
            #[cfg(target_os = "linux")]
            Self::OdinQa { file, .. } => {
                use std::os::fd::AsRawFd;
                Some(format!("/proc/self/fd/{}", file.as_raw_fd()).into())
            }
        }
    }
}

fn should_skip_boot_window_icon(
    odin_session_env: bool,
    wayland_display: Option<&std::ffi::OsStr>,
    xdg_session_type: Option<&str>,
) -> bool {
    if odin_session_env {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if wayland_display.is_some_and(|v| !v.is_empty())
            || xdg_session_type.is_some_and(|v| v.eq_ignore_ascii_case("wayland"))
        {
            return true;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (wayland_display, xdg_session_type);
    false
}

fn load_or_rasterize_window_icon(size: u32, cache_path: Option<&std::path::Path>) -> egui::IconData {
    let expected_len = (size as usize).saturating_mul(size as usize).saturating_mul(4);
    if let Some(path) = cache_path {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if !meta.file_type().is_symlink() && meta.is_file() && meta.len() == expected_len as u64 {
                if let Ok(rgba) = std::fs::read(path) {
                    if rgba.len() == expected_len {
                        return egui::IconData { rgba, width: size, height: size };
                    }
                }
            }
        }
    }
    let icon = ui::brand::window_icon(size);
    if let Some(path) = cache_path {
        if icon.rgba.len() == expected_len {
            let path = path.to_path_buf();
            let bytes = icon.rgba.clone();
            let _ = std::thread::Builder::new().name("icon-cache-save".into()).spawn(move || {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let tmp = path.with_extension("rgba.tmp");
                if std::fs::write(&tmp, &bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            });
        }
    }
    icon
}

// Preview never participates in the global instance link interface. Both
// explicitly validated QA scopes must likewise stay separate, even without
// private play. Ordinary --separate only bypasses forwarding, as before.
pub(crate) fn instance_links_allowed(preview_active: bool, isolated: bool) -> bool {
    !preview_active && !isolated
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StartupFlags {
    adwaita_helper: bool,
    separate: bool,
    steam_link: Option<String>,
    big_picture_request: Option<&'static str>,
}

impl StartupFlags {
    fn parse(args: &[std::ffi::OsString]) -> Self {
        let mut flags = Self::default();
        if args.is_empty() {
            return flags;
        }
        for arg in args {
            let Some(s) = arg.to_str() else { continue };
            match s {
                "--adwaita-helper" => flags.adwaita_helper = true,
                "--separate" => flags.separate = true,
                _ if flags.steam_link.is_none() && s.starts_with("steam://") => {
                    flags.steam_link = Some(s.to_owned());
                }
                _ => {}
            }
        }
        flags.big_picture_request = links::big_picture_request(args.iter().filter_map(|a| a.to_str()));
        flags
    }

    fn primary_start_request(&self, preview_active: bool, isolated: bool) -> Option<&str> {
        (instance_links_allowed(preview_active, isolated) && !self.separate).then(|| self.forward_request(false))
    }

    fn startup_link(self, preview_active: bool, isolated: bool) -> Option<String> {
        if instance_links_allowed(preview_active, isolated) { self.steam_link } else { None }
    }

    fn forward_request<'a>(&'a self, preview_active: bool) -> &'a str {
        let link = (!preview_active).then_some(self.steam_link.as_deref()).flatten();
        link.or(self.big_picture_request).unwrap_or("show")
    }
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
        let dm = match std::fs::symlink_metadata(dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut b = std::fs::DirBuilder::new();
                b.recursive(true).mode(0o700);
                b.create(dir).ok()?;
                std::fs::symlink_metadata(dir).ok()?
            }
            Err(_) => return None,
        };
        if dm.file_type().is_symlink() || !dm.is_dir() {
            return None;
        }
        if dm.permissions().mode() & 0o777 != 0o700 {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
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
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(dir).ok()?;
            }
            Err(_) => return None,
        }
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
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,eframe=warn,egui_glow=warn".into());
    let dir = client::store::config_dir();
    let file = open_log_file(&dir);
    let to_file = file.map(|f| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            // Only the QA runner collecting the process trace should receive frame receipts.
            .with_filter(tracing_subscriber::filter::filter_fn(|m| m.target() != "aurora::qa_present"))
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(to_file)
        .init();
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
mod odin_qa_persistence {
    use super::NativePersistence;
    use std::{ffi::OsStr, path::Path};

    #[test]
    fn normal_and_preview_paths_stay_independent_and_invalid_qa_never_falls_back() {
        for enabled in [false, true] {
            let selected = NativePersistence::select(None, None, enabled).unwrap();
            assert!(selected.path().is_none());
            let qa_dir = selected.accessibility_root(enabled).qa_directory();
            if enabled {
                assert_eq!(qa_dir.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            } else {
                assert!(qa_dir.unwrap().is_none());
            }
            let dir = Path::new("preview");
            let preview = NativePersistence::select(Some(dir), Some(OsStr::new("")), enabled).unwrap();
            assert_eq!(preview.path(), Some(dir.join("preview.ron")));
            assert!(preview.accessibility_root(enabled).qa_directory().unwrap().is_none());
        }
        for bad in ["", "qa-app.ron", "/tmp/agy-qa-/qa-app.ron", "/tmp/agy-qa-x/app.ron",
            "/tmp/agy-qa-x/../qa-app.ron", "/tmp/agy-qa-x/./qa-app.ron",
            "/tmp/agy-qa-x//qa-app.ron", "/tmp/agy-qa-x/dir/qa-app.ron", "/home/user/qa-app.ron"] {
            assert!(NativePersistence::select(None, Some(OsStr::new(bad)), true).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn requires_preseeded_private_copy_and_autosaves_follow_only_the_pinned_inode() {
        use std::{fs, os::unix::fs::{PermissionsExt, symlink}};
        let dir = tempfile::Builder::new().prefix("agy-qa-").tempdir_in("/tmp").unwrap();
        let path = dir.path().join("qa-app.ron");
        let choose = || NativePersistence::select(None, Some(path.as_os_str()), true);
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(choose().is_err() && !path.exists());
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(choose().is_err());
        fs::write(&path, b"{}").unwrap();
        assert!(NativePersistence::select(None, Some(path.as_os_str()), false).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(choose().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
        assert!(choose().is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let selected = choose().unwrap();
        let pinned = selected.path().unwrap();
        assert_eq!(fs::read(&pinned).unwrap(), b"{}");
        let original = dir.path().join("original.ron");
        let outside = dir.path().join("untouched.ron");
        fs::rename(&path, &original).unwrap();
        fs::write(&outside, b"unchanged").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(choose().is_err());
        fs::write(&pinned, b"saved").unwrap();
        assert_eq!(fs::read(&original).unwrap(), b"saved");
        assert_eq!(fs::read(&outside).unwrap(), b"unchanged");
        fs::rename(&path, dir.path().join("symlink")).unwrap();
        fs::hard_link(&outside, &path).unwrap();
        assert!(choose().is_err());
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

#[cfg(test)]
mod startup_flag_tests {
    use super::{StartupFlags, links, open_log_file};
    use std::ffi::OsString;
    use std::io::Write;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn empty_args_produce_default_show_request() {
        let flags = StartupFlags::parse(&[]);
        assert_eq!(flags, StartupFlags::default());
        assert_eq!(flags.forward_request(false), "show");
        assert_eq!(flags.forward_request(true), "show");
    }

    #[test]
    fn w113_isolated_launch_skips_primary_forwarding_and_pending_update() {
        for args in [&[][..], &["--bigpicture"][..], &["steam://rungameid/570"][..]] {
            let flags = StartupFlags::parse(&os_args(args));
            assert_eq!(flags.primary_start_request(false, false), Some(flags.forward_request(false)));
            assert_eq!(flags.primary_start_request(false, true), None);
            assert_eq!(flags.primary_start_request(true, false), None);
        }
        let separate = StartupFlags::parse(&os_args(&["--separate", "steam://open/downloads"]));
        assert_eq!(separate.primary_start_request(false, false), None);
        assert_eq!(separate.steam_link.as_deref(), Some("steam://open/downloads"));
    }

    #[test]
    fn w114_qa_link_ingress_disables_forwarding_startup_uri_and_registration_gate() {
        for args in [
            &["steam://rungameid/570"][..],
            &["--bigpicture", "steam://install/570"][..],
            &["--separate", "steam://open/downloads"][..],
        ] {
            for (preview, isolated) in [(false,true),(true,false),(true,true)] {
                let flags=StartupFlags::parse(&os_args(args));
                // Same predicate guards _uri_session; e.g. a transfer or
                // cloud QA start cannot register even when odin_uri is enabled.
                assert!(!super::instance_links_allowed(preview, isolated));
                assert_eq!(flags.primary_start_request(preview, isolated),None);
                assert_eq!(flags.startup_link(preview, isolated),None);
            }
            let flags=StartupFlags::parse(&os_args(args));
            let expected=flags.steam_link.clone();
            assert!(super::instance_links_allowed(false,false));
            assert_eq!(flags.startup_link(false,false),expected);
        }
        // Non-URI command line controls survive the isolated parse; the BP
        // constructor independently consumes them and normal forwarding still
        // prioritizes a Steam link over a BP request.
        let flags=StartupFlags::parse(&os_args(&["--bigpicture", "steam://rungameid/570"]));
        assert_eq!(flags.big_picture_request,Some(links::BIG_PICTURE));
        assert_eq!(flags.forward_request(false),"steam://rungameid/570");
    }

    #[test]
    fn steam_link_takes_priority_unless_preview_is_active() {
        let flags = StartupFlags::parse(&os_args(&[
            "--bigpicture",
            "steam://rungameid/570",
            "steam://rungameid/730",
        ]));
        assert_eq!(flags.steam_link.as_deref(), Some("steam://rungameid/570"));
        assert_eq!(flags.big_picture_request, Some(links::BIG_PICTURE));
        assert_eq!(flags.forward_request(false), "steam://rungameid/570");
        assert_eq!(flags.forward_request(true), links::BIG_PICTURE);
    }

    #[test]
    fn parses_separate_adwaita_and_deck_window_flags() {
        let flags = StartupFlags::parse(&os_args(&[
            "--separate",
            "--adwaita-helper",
            "--steam-deck=window",
        ]));
        assert!(flags.separate);
        assert!(flags.adwaita_helper);
        assert_eq!(flags.steam_link, None);
        assert_eq!(flags.big_picture_request, Some(links::DECK_PREVIEW_WINDOW));
        assert_eq!(flags.forward_request(false), links::DECK_PREVIEW_WINDOW);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_args_are_ignored_without_panicking() {
        use std::os::unix::ffi::OsStringExt;
        let args = vec![
            OsString::from_vec(vec![0xFF, 0xFE]),
            OsString::from("--separate"),
            OsString::from("steam://open/downloads"),
        ];
        let flags = StartupFlags::parse(&args);
        assert!(flags.separate);
        assert_eq!(flags.steam_link.as_deref(), Some("steam://open/downloads"));
    }

    #[test]
    fn open_log_file_rotates_on_existing_directory() {
        let temp = tempfile::Builder::new().prefix("aurora-log-rotate-").tempdir().unwrap();
        let dir = temp.path().join("cfg");
        {
            let mut first = open_log_file(&dir).expect("creates initial aurora.log");
            first.write_all(b"run-1\n").unwrap();
        }
        {
            let mut second = open_log_file(&dir).expect("rotates existing aurora.log");
            second.write_all(b"run-2\n").unwrap();
        }
        assert_eq!(std::fs::read_to_string(dir.join("aurora.old.log")).unwrap(), "run-1\n");
        assert_eq!(std::fs::read_to_string(dir.join("aurora.log")).unwrap(), "run-2\n");
    }

    #[test]
    fn boot_window_icon_skips_odin_and_reuses_cached_rgba() {
        assert!(super::should_skip_boot_window_icon(true, None, None));
        #[cfg(target_os = "linux")]
        {
            assert!(super::should_skip_boot_window_icon(false, Some(std::ffi::OsStr::new("wayland-0")), None));
            assert!(super::should_skip_boot_window_icon(false, None, Some("wayland")));
            assert!(!super::should_skip_boot_window_icon(false, None, Some("x11")));
        }

        let temp = tempfile::Builder::new().prefix("aurora-icon-cache-").tempdir().unwrap();
        let cache = temp.path().join("window-icon-16.rgba");
        let fake_rgba = vec![0xABu8; 16 * 16 * 4];
        std::fs::write(&cache, &fake_rgba).unwrap();
        let loaded = super::load_or_rasterize_window_icon(16, Some(&cache));
        assert_eq!(loaded.width, 16);
        assert_eq!(loaded.height, 16);
        assert_eq!(loaded.rgba, fake_rgba);
    }
}
