//! Cached host system status and serialized non-blocking controls for Big Picture /
//! Steam Deck Game Mode: local clock, battery, Linux audio volume/mute, backlight
//! brightness, and session info. All device writes are serialized and coalesced on a
//! single background worker so rapid controller steps never land out of order.

use std::sync::atomic::AtomicBool;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod controls;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod telemetry;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use controls::{Backlight, Output, RadioState, SystemMonitor};
// Radio outcomes are pure data: portable QAM tests do not need the device worker.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod radio_error;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub use radio_error::RadioError;
// QAM reads the existing snapshot type; keep the controls implementation
// private instead of exposing all of its device-control entry points.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use controls::Controls;
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
pub use controls::Target;

/// System power (lock, sleep, restart, shut down) through logind. Portable
/// capability/confirmation logic; the live bus is compiled on Linux only.
pub(crate) mod power;
pub(crate) use power::PowerMonitor;
/// P06c.04: Strict system-process protection guard for task termination and cleanup.
pub(crate) mod process_guard;

pub(crate) mod display_ergonomics;
pub(crate) mod net_diag;
pub(crate) mod dock_profile;
pub(crate) mod audio_mixer;
pub(crate) mod hardware_info;
pub(crate) mod family_pin;
pub(crate) mod notif_rules;
pub(crate) mod accessibility;
pub(crate) mod armada_power;
pub(crate) mod bluez_manager;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod clock;
pub(crate) mod clock_recovery;
pub(crate) mod panel_refresh;
pub(crate) mod recording;
pub(crate) mod recording_audio;

impl SystemStatus {
    pub(crate) fn battery_display(&self, bolt: &str) -> Option<String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.battery_badge(bolt) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { self.battery_percent.map(|p| if self.battery_charging { format!("{bolt} {p}%") } else { format!("{p}%") }) }
    }

    /// Availability and an in-flight Wi-Fi write invalidate the published
    /// association. General control loading can also be an audio-only read.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn wifi_snapshot_unsettled(&self) -> bool {
        self.controls.unavailable || self.controls.wifi_read_pending()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn visible_wifi_link(&self) -> telemetry::Wifi {
        net_diag::default_network_details::published_link(
            self.health.wifi,
            self.wifi_snapshot_unsettled(),
            self.health.wifi_details.rfkill_blocked || self.health.wifi_details.airplane_mode,
        )
    }

    /// Read-only header association evidence, independent of signal strength.
    /// The existing visible sample already clears stale/pending writes.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn header_wifi_association(&self) -> (Option<bool>, bool) {
        match self.visible_wifi_link() {
            telemetry::Wifi::Connected => (Some(true), false),
            telemetry::Wifi::Disconnected | telemetry::Wifi::Blocked | telemetry::Wifi::Unavailable => (Some(false), false),
            telemetry::Wifi::Connecting => (None, true),
            telemetry::Wifi::Unknown => (None, false),
        }
    }

    /// Distinguish affirmative link-down evidence from a pending/missing sample.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn wifi_known_disconnected(&self) -> bool {
        matches!(
            self.visible_wifi_link(),
            telemetry::Wifi::Disconnected | telemetry::Wifi::Blocked | telemetry::Wifi::Unavailable
        )
    }

    pub(crate) fn bluetooth_active(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            matches!(self.effective_bluetooth_power(), telemetry::BluetoothPower::On)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            false
        }
    }
}

static RUNTIME_TOUCHSCREEN: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct HostHardwareInfo {
    session_label: String,
    is_steam_deck: bool,
    has_touchscreen: bool,
    display_ppi: Option<f32>,
}

static HARDWARE: OnceLock<HostHardwareInfo> = OnceLock::new();

fn host_hardware_info() -> &'static HostHardwareInfo {
    HARDWARE.get_or_init(|| {
        let is_steam_deck = detect_steam_deck();
        let has_touchscreen = detect_touchscreen(is_steam_deck);
        let display_ppi = detect_display_ppi(is_steam_deck);
        let session_label = detect_session_label();
        HostHardwareInfo { session_label, is_steam_deck, has_touchscreen, display_ppi }
    })
}

/// Read-only snapshot rendered by the top bar, Quick Access drawer, and System settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemStatus {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) health: telemetry::Health,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub controls: controls::Controls,
    /// Local wall-clock time formatted as `HH:MM`.
    pub clock: String,
    /// Seconds until the next minute boundary (for idle repaint scheduling).
    pub secs_until_next_minute: u64,
    /// Battery charge 0..=100 if a battery supply is present.
    pub battery_percent: Option<u8>,
    /// True when plugged in and actively charging or at full charge (`Full`).
    pub battery_charging: bool,
    /// Master output volume 0..=100 if readable.
    pub volume_percent: Option<u8>,
    /// Master output mute state.
    pub volume_muted: bool,
    /// Default capture source (microphone) input gain 0..=100 if readable.
    pub mic_volume_percent: Option<u8>,
    /// Default capture source (microphone) mute state.
    pub mic_muted: bool,
    /// Display backlight brightness 0..=100 if readable.
    pub brightness_percent: Option<u8>,
    /// Whether the current host exposes writable backlight controls.
    pub can_set_brightness: bool,
    /// Whether the current host exposes volume controls.
    pub can_set_volume: bool,
    /// Whether the current host exposes microphone input gain controls.
    pub can_set_mic: bool,
    /// Short display/session description (e.g. "Gamescope", "Wayland", "X11", "Windows").
    pub session_label: String,
    /// True when running on Steam Deck hardware or a SteamOS/Gamescope handheld session.
    pub is_steam_deck: bool,
    /// True when a direct touchscreen is detected (or touch input has been observed).
    pub has_touchscreen: bool,
    /// Estimated physical display density in pixels per inch (from EDID or Deck hardware).
    pub display_ppi: Option<f32>,
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct SharedAudio {
    volume_percent: Option<u8>,
    pre_mute_volume: Option<u8>,
    volume_muted: bool,
    can_control: bool,
    mic_volume_percent: Option<u8>,
    mic_muted: bool,
    can_control_mic: bool,
    last_refresh: Option<Instant>,
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
#[derive(Default)]
struct PendingControls {
    refresh_audio: bool,
    set_volume: Option<u8>,
    set_mute: Option<bool>,
    set_mic_volume: Option<u8>,
    set_brightness: Option<(Option<std::path::PathBuf>, u8)>,
    ctx: Option<egui::Context>,
    shutdown: bool,
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
struct ControlWorker {
    queue: Arc<(Mutex<PendingControls>, Condvar)>,
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
impl ControlWorker {
    fn spawn(audio: Arc<Mutex<SharedAudio>>) -> Self {
        let queue = Arc::new((Mutex::new(PendingControls::default()), Condvar::new()));
        let worker_q = Arc::clone(&queue);
        let _ = std::thread::Builder::new()
            .name("bp-sys-ctrl".into())
            .spawn(move || loop {
                let (refresh, vol, mute, mic_vol, bright, ctx) = {
                    let (lock, cv) = &*worker_q;
                    let mut st = lock.lock().unwrap();
                    while !st.shutdown
                        && !st.refresh_audio
                        && st.set_volume.is_none()
                        && st.set_mute.is_none()
                        && st.set_mic_volume.is_none()
                        && st.set_brightness.is_none()
                    {
                        st = cv.wait(st).unwrap();
                    }
                    if st.shutdown {
                        return;
                    }
                    let refresh = std::mem::take(&mut st.refresh_audio);
                    let vol = st.set_volume.take();
                    let mute = st.set_mute.take();
                    let mic_vol = st.set_mic_volume.take();
                    let bright = st.set_brightness.take();
                    let ctx = st.ctx.take();
                    (refresh, vol, mute, mic_vol, bright, ctx)
                };

                if let Some((dir, pct)) = bright {
                    linux_set_brightness(dir.as_deref(), pct);
                }
                if let Some(pct) = vol {
                    linux_set_volume(pct);
                }
                if let Some(muted) = mute {
                    linux_set_mute(muted);
                }
                if let Some(pct) = mic_vol {
                    linux_set_mic_volume(pct);
                }
                if refresh || vol.is_some() || mute.is_some() {
                    let result = linux_read_volume();
                    // Only overwrite displayed audio state if no newer write was queued while we ran.
                    let newer_pending = {
                        let st = worker_q.0.lock().unwrap();
                        st.set_volume.is_some() || st.set_mute.is_some()
                    };
                    if !newer_pending
                        && let Ok(mut shared) = audio.lock()
                    {
                        match result {
                            Some((v, m)) => {
                                if m && v == 0 && shared.pre_mute_volume.is_some() {
                                    shared.volume_percent = shared.pre_mute_volume;
                                } else {
                                    if v > 0 {
                                        shared.pre_mute_volume = Some(v);
                                    }
                                    shared.volume_percent = Some(v);
                                }
                                shared.volume_muted = m;
                                shared.can_control = true;
                            }
                            None => {
                                shared.can_control = false;
                            }
                        }
                        shared.last_refresh = Some(Instant::now());
                    }
                }
                if refresh || mic_vol.is_some() {
                    let mic_result = linux_read_mic_volume();
                    let newer_mic_pending = {
                        let st = worker_q.0.lock().unwrap();
                        st.set_mic_volume.is_some()
                    };
                    if !newer_mic_pending
                        && let Ok(mut shared) = audio.lock()
                    {
                        match mic_result {
                            Some((v, m)) => {
                                shared.mic_volume_percent = Some(v.min(100));
                                shared.mic_muted = m;
                                shared.can_control_mic = true;
                            }
                            None => {
                                shared.mic_volume_percent = None;
                                shared.mic_muted = false;
                                shared.can_control_mic = false;
                            }
                        }
                        shared.last_refresh = Some(Instant::now());
                    }
                }
                if let Some(c) = ctx {
                    c.request_repaint_of(egui::ViewportId::ROOT);
                }
            });
        Self { queue }
    }

    fn update(&self, f: impl FnOnce(&mut PendingControls)) {
        let (lock, cv) = &*self.queue;
        let mut st = lock.lock().unwrap();
        f(&mut st);
        cv.notify_one();
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
impl Drop for ControlWorker {
    fn drop(&mut self) {
        self.update(|st| st.shutdown = true);
    }
}

/// Manages TTL-cached system readings and serialized non-blocking audio/brightness adjustments.
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub struct SystemMonitor {
    last_sysfs_poll: Option<Instant>,
    battery_percent: Option<u8>,
    battery_charging: bool,
    brightness_percent: Option<u8>,
    can_set_brightness: bool,
    #[cfg(target_os = "linux")]
    backlight_dir: Option<std::path::PathBuf>,
    audio: Arc<Mutex<SharedAudio>>,
    #[cfg(target_os = "linux")]
    worker: Option<ControlWorker>,
    session_label: String,
    is_steam_deck: bool,
    has_touchscreen: bool,
    display_ppi: Option<f32>,
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
impl Default for SystemMonitor {
    fn default() -> Self {
        let host = host_hardware_info();
        Self {
            last_sysfs_poll: None,
            battery_percent: None,
            battery_charging: false,
            brightness_percent: None,
            can_set_brightness: false,
            #[cfg(target_os = "linux")]
            backlight_dir: None,
            audio: Arc::new(Mutex::new(SharedAudio::default())),
            #[cfg(target_os = "linux")]
            worker: None,
            session_label: host.session_label.clone(),
            is_steam_deck: host.is_steam_deck,
            has_touchscreen: host.has_touchscreen,
            display_ppi: host.display_ppi,
        }
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
impl SystemMonitor {
    pub fn is_steam_deck(&self) -> bool {
        self.is_steam_deck
    }

    pub fn has_touchscreen(&self) -> bool {
        self.has_touchscreen || RUNTIME_TOUCHSCREEN.load(Ordering::Relaxed)
    }

    pub fn display_ppi(&self) -> Option<f32> {
        self.display_ppi
    }

    /// Latch touchscreen presence once a real touch event is observed at runtime
    /// (covers sandboxed environments where `/sys/class/input` is hidden).
    pub fn mark_touchscreen(&mut self) {
        self.has_touchscreen = true;
        RUNTIME_TOUCHSCREEN.store(true, Ordering::Relaxed);
    }

    #[cfg(target_os = "linux")]
    fn worker(&mut self) -> &ControlWorker {
        let audio = Arc::clone(&self.audio);
        self.worker.get_or_insert_with(|| ControlWorker::spawn(audio))
    }

    /// Return the current cached status, refreshing lightweight sysfs files at most every 15s
    /// and kicking a coalesced async audio probe when `want_audio` is true and stale (>4s).
    pub fn snapshot(&mut self, want_audio: bool, ctx: Option<&egui::Context>) -> SystemStatus {
        let now = Instant::now();
        if self.last_sysfs_poll.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(15)) {
            self.last_sysfs_poll = Some(now);
            self.refresh_sysfs();
        }
        if want_audio {
            self.maybe_refresh_audio(ctx);
        }
        let (clock, secs_until_next_minute) = local_clock_hm();
        let audio = self.audio.lock().unwrap();
        SystemStatus {
            clock,
            secs_until_next_minute,
            battery_percent: self.battery_percent,
            battery_charging: self.battery_charging,
            volume_percent: audio.volume_percent,
            volume_muted: audio.volume_muted,
            mic_volume_percent: audio.mic_volume_percent,
            mic_muted: audio.mic_muted,
            brightness_percent: self.brightness_percent,
            can_set_brightness: self.can_set_brightness,
            can_set_volume: audio.can_control,
            can_set_mic: audio.can_control_mic,
            session_label: self.session_label.clone(),
            is_steam_deck: self.is_steam_deck,
            has_touchscreen: self.has_touchscreen(),
            display_ppi: self.display_ppi,
        }
    }

    /// Force a sysfs + audio refresh (e.g. when Quick Access opens).
    pub fn refresh_now(&mut self, ctx: Option<&egui::Context>) {
        self.last_sysfs_poll = Some(Instant::now());
        self.refresh_sysfs();
        if let Ok(mut audio) = self.audio.lock() {
            audio.last_refresh = None;
        }
        self.maybe_refresh_audio(ctx);
    }

    /// Adjust system master volume to `percent` (0..=100), coalesced on the control worker.
    pub fn set_volume(&mut self, percent: u8, ctx: Option<egui::Context>) {
        let clamped = percent.min(100);
        if let Ok(mut audio) = self.audio.lock() {
            audio.volume_percent = Some(clamped);
            if clamped > 0 {
                audio.pre_mute_volume = Some(clamped);
                audio.volume_muted = false;
            }
        }
        #[cfg(target_os = "linux")]
        {
            self.worker().update(|st| {
                st.set_volume = Some(clamped);
                if clamped > 0 {
                    st.set_mute = Some(false);
                }
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }

    /// Toggle system master mute, coalesced on the control worker while preserving
    /// the exact prior volume percentage across mute/unmute transitions.
    pub fn toggle_mute(&mut self, ctx: Option<egui::Context>) {
        let (target_muted, restore_vol) = if let Ok(mut audio) = self.audio.lock() {
            let SharedAudio { volume_percent, volume_muted, pre_mute_volume, .. } = &mut *audio;
            apply_mute_toggle(volume_percent, volume_muted, pre_mute_volume)
        } else {
            return;
        };
        #[cfg(target_os = "linux")]
        {
            self.worker().update(|st| {
                if let Some(pct) = restore_vol {
                    st.set_volume = Some(pct);
                }
                st.set_mute = Some(target_muted);
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (target_muted, restore_vol, ctx);
        }
    }

    /// Adjust default microphone input gain to `percent` (0..=100), coalesced on the control worker.
    pub fn set_mic_volume(&mut self, percent: u8, ctx: Option<egui::Context>) {
        let clamped = percent.min(100);
        if let Ok(mut audio) = self.audio.lock() {
            audio.mic_volume_percent = Some(clamped);
            audio.mic_muted = clamped == 0;
        }
        #[cfg(target_os = "linux")]
        {
            self.worker().update(|st| {
                st.set_mic_volume = Some(clamped);
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }

    /// Adjust display backlight brightness (5..=100), coalesced on the control worker.
    pub fn set_brightness(&mut self, percent: u8, ctx: Option<egui::Context>) {
        let clamped = percent.clamp(5, 100);
        self.brightness_percent = Some(clamped);
        #[cfg(target_os = "linux")]
        {
            let dir = self.backlight_dir.clone();
            self.worker().update(|st| {
                st.set_brightness = Some((dir, clamped));
                if let Some(c) = ctx {
                    st.ctx = Some(c);
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }

    fn refresh_sysfs(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if let Some((pct, charging)) = linux_read_battery() {
                self.battery_percent = Some(pct);
                self.battery_charging = charging;
            } else {
                self.battery_percent = None;
                self.battery_charging = false;
            }
            if let Some((dir, pct, writable)) = linux_read_backlight() {
                self.backlight_dir = Some(dir);
                self.brightness_percent = Some(pct);
                self.can_set_brightness = writable;
            } else {
                self.backlight_dir = None;
                self.brightness_percent = None;
                self.can_set_brightness = false;
            }
        }
    }

    fn maybe_refresh_audio(&mut self, ctx: Option<&egui::Context>) {
        #[cfg(target_os = "linux")]
        {
            let stale = self
                .audio
                .lock()
                .ok()
                .is_none_or(|a| a.last_refresh.is_none_or(|t| t.elapsed() >= Duration::from_secs(4)));
            if stale {
                let ctx = ctx.cloned();
                self.worker().update(|st| {
                    st.refresh_audio = true;
                    if let Some(c) = ctx {
                        st.ctx = Some(c);
                    }
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ctx;
    }
}

fn detect_session_label() -> String {
    #[cfg(target_os = "linux")]
    {
        if gamescope_session() {
            return "Gamescope".into();
        }
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return "Wayland".into();
        }
        if std::env::var_os("DISPLAY").is_some() {
            return "X11".into();
        }
        "Linux".into()
    }
    #[cfg(windows)]
    {
        "Windows".into()
    }
    #[cfg(target_os = "macos")]
    {
        "macOS".into()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        std::env::consts::OS.into()
    }
}

/// Read a small UTF-8 file (capped to avoid unbounded reads from unexpected files).
#[cfg(target_os = "linux")]
fn read_small_text(path: &std::path::Path, max_bytes: usize) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(256));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Read a small binary file (capped to `max_bytes`).
#[cfg(target_os = "linux")]
fn read_small_bytes(path: &std::path::Path, max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(512));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn parse_env_bool(key: &str) -> Option<bool> {
    let val = std::env::var(key).ok()?;
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Pure Steam Deck / handheld session detector for deterministic unit testing.
pub(crate) fn detect_steam_deck_from(
    env_override: Option<bool>,
    dmi_vendor: Option<&str>,
    dmi_product: Option<&str>,
    dmi_board: Option<&str>,
    dmi_family: Option<&str>,
    gamescope_session: bool,
    os_release: Option<&str>,
) -> bool {
    if let Some(forced) = env_override {
        return forced;
    }
    let vendor_is_valve = dmi_vendor.is_some_and(|v| v.trim().to_ascii_lowercase().contains("valve"));
    if vendor_is_valve {
        let is_deck_model = [dmi_product, dmi_board]
            .into_iter()
            .flatten()
            .any(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "jupiter" | "galileo"));
        let is_deck_family = dmi_family.is_some_and(|f| {
            let low = f.trim().to_ascii_lowercase();
            low.contains("steam deck") || low.contains("aerith") || low.contains("sephiroth")
        });
        if is_deck_model || is_deck_family {
            return true;
        }
    }
    if gamescope_session {
        return true;
    }
    if let Some(text) = os_release {
        for line in text.lines() {
            let line = line.trim();
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                if (k == "ID" && v.eq_ignore_ascii_case("steamos"))
                    || (k == "VARIANT_ID" && v.eq_ignore_ascii_case("steamdeck"))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn deck_override() -> Option<bool> {
    parse_env_bool("AURORA_STEAM_DECK")
        .or_else(|| parse_env_bool("STEAM_DECK"))
        .or_else(|| parse_env_bool("SteamDeck"))
}

#[cfg(target_os = "linux")]
fn gamescope_session() -> bool {
    #[cfg(target_arch = "aarch64")]
    let marker = client::odin_display::gamescope_display_present();
    #[cfg(not(target_arch = "aarch64"))]
    let marker = std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some();
    marker
        || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|v| v.to_ascii_lowercase().contains("gamescope"))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn initial_deck_mode() -> bool {
    // Startup precedes the first frame. Keep session and explicit overrides
    // available without touching DMI, /etc or a display driver on the UI.
    deck_override().unwrap_or_else(gamescope_session)
}

/// Detect whether Aurora is running on Steam Deck hardware or a SteamOS/Gamescope session.
/// Works in both Game Mode (Gamescope) and Desktop Mode (KDE Plasma), including inside Flatpak.
pub fn detect_steam_deck() -> bool {
    let env_override = deck_override();
    #[cfg(target_os = "linux")]
    {
        let dmi = std::path::Path::new("/sys/devices/virtual/dmi/id");
        let vendor = read_small_text(&dmi.join("sys_vendor"), 256);
        let product = read_small_text(&dmi.join("product_name"), 256);
        let board = read_small_text(&dmi.join("board_name"), 256);
        let family = read_small_text(&dmi.join("product_family"), 256);
        let gamescope = gamescope_session();
        let os_release = read_small_text(std::path::Path::new("/run/host/os-release"), 8192)
            .or_else(|| read_small_text(std::path::Path::new("/etc/os-release"), 8192));
        detect_steam_deck_from(
            env_override,
            vendor.as_deref(),
            product.as_deref(),
            board.as_deref(),
            family.as_deref(),
            gamescope,
            os_release.as_deref(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        detect_steam_deck_from(env_override, None, None, None, None, false, None)
    }
}

/// Test whether `bit` is set in a Linux sysfs space-separated hex bitmask
/// (MSB word first, `word_bits` per word: 64 on 64-bit kernels, 32 on 32-bit kernels).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn hex_bitmask_has_bit(mask: &str, bit: usize, word_bits: usize) -> bool {
    if word_bits == 0 {
        return false;
    }
    let words: Vec<&str> = mask.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let word_idx_from_lsb = bit / word_bits;
    if word_idx_from_lsb >= words.len() {
        return false;
    }
    let word_str = words[words.len() - 1 - word_idx_from_lsb];
    let Ok(val) = u64::from_str_radix(word_str, 16) else {
        return false;
    };
    let shift = bit % word_bits;
    shift < 64 && ((val >> shift) & 1) != 0
}

/// Determine whether a Linux `/sys/class/input/inputN` device is a direct touchscreen
/// (excluding indirect trackpads and pen-only graphics tablets).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_input_has_touchscreen(
    properties_hex: &str,
    ev_hex: &str,
    abs_hex: &str,
    key_hex: &str,
    word_bits: usize,
) -> bool {
    const INPUT_PROP_DIRECT: usize = 1;
    const EV_ABS: usize = 3;
    const ABS_MT_POSITION_X: usize = 0x35;
    const BTN_TOOL_PEN: usize = 0x140;
    const BTN_TOUCH: usize = 0x14a;

    if !hex_bitmask_has_bit(properties_hex, INPUT_PROP_DIRECT, word_bits)
        || !hex_bitmask_has_bit(ev_hex, EV_ABS, word_bits)
    {
        return false;
    }
    let has_mt = hex_bitmask_has_bit(abs_hex, ABS_MT_POSITION_X, word_bits);
    let has_touch = hex_bitmask_has_bit(key_hex, BTN_TOUCH, word_bits);
    let is_pen = hex_bitmask_has_bit(key_hex, BTN_TOOL_PEN, word_bits);
    has_mt || (has_touch && !is_pen)
}

/// Detect whether a direct touchscreen is attached (or Steam Deck hardware is present).
pub fn detect_touchscreen(is_steam_deck: bool) -> bool {
    if let Some(forced) = parse_env_bool("AURORA_TOUCHSCREEN") {
        return forced;
    }
    if is_steam_deck {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        let word_bits = usize::BITS as usize;
        if let Ok(entries) = std::fs::read_dir("/sys/class/input") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                if !s.starts_with("input") || !s[5..].bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let dir = entry.path();
                let props = read_small_text(&dir.join("properties"), 256).unwrap_or_default();
                let ev = read_small_text(&dir.join("capabilities/ev"), 256).unwrap_or_default();
                let abs = read_small_text(&dir.join("capabilities/abs"), 512).unwrap_or_default();
                let key = read_small_text(&dir.join("capabilities/key"), 1024).unwrap_or_default();
                if parse_input_has_touchscreen(&props, &ev, &abs, &key, word_bits) {
                    return true;
                }
            }
        }
    }
    false
}

/// Parse physical display density (PPI) from a standard 128+ byte EDID block.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_edid_ppi(edid: &[u8]) -> Option<f32> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid.len() < 128 || edid[..8] != HEADER {
        return None;
    }
    // Detailed Timing Descriptor 0 (bytes 54..72): native pixel size & millimeter dimensions.
    let pixel_clock = u16::from_le_bytes([edid[54], edid[55]]);
    if pixel_clock != 0 {
        let px_w = u32::from(edid[56]) | (u32::from(edid[58] & 0xF0) << 4);
        let px_h = u32::from(edid[59]) | (u32::from(edid[61] & 0xF0) << 4);
        let mm_w = u32::from(edid[66]) | (u32::from(edid[68] & 0xF0) << 4);
        let mm_h = u32::from(edid[67]) | (u32::from(edid[68] & 0x0F) << 8);
        let (mm_w, mm_h) = if mm_w > 0 && mm_h > 0 {
            (mm_w as f32, mm_h as f32)
        } else if edid[21] > 0 && edid[22] > 0 {
            (f32::from(edid[21]) * 10.0, f32::from(edid[22]) * 10.0)
        } else {
            return None;
        };
        if px_w >= 320 && px_h >= 240 && mm_w >= 40.0 && mm_h >= 40.0 {
            let ppi_x = px_w as f32 / (mm_w / 25.4);
            let ppi_y = px_h as f32 / (mm_h / 25.4);
            let ppi = (ppi_x + ppi_y) * 0.5;
            if (45.0..=500.0).contains(&ppi) {
                return Some(ppi);
            }
        }
    }
    None
}

/// Detect physical display PPI (Linux DRM EDID, falling back to Steam Deck panel density).
pub fn detect_display_ppi(is_steam_deck: bool) -> Option<f32> {
    if let Ok(raw) = std::env::var("AURORA_DISPLAY_PPI")
        && let Ok(v) = raw.trim().parse::<f32>()
        && (45.0..=500.0).contains(&v)
    {
        return Some(v);
    }
    #[cfg(target_os = "linux")]
    {
        let mut fallback_ppi: Option<f32> = None;
        if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                if !s.starts_with("card") || !s.contains('-') {
                    continue;
                }
                let dir = entry.path();
                let status = read_small_text(&dir.join("status"), 64).unwrap_or_default();
                if !status.trim().eq_ignore_ascii_case("connected") {
                    continue;
                }
                let enabled = read_small_text(&dir.join("enabled"), 64).unwrap_or_default();
                if !enabled.trim().eq_ignore_ascii_case("enabled") {
                    continue;
                }
                let Some(edid) = read_small_bytes(&dir.join("edid"), 512) else {
                    continue;
                };
                let Some(ppi) = parse_edid_ppi(&edid) else {
                    continue;
                };
                // Prefer built-in panel (eDP / DSI) if present; otherwise remember first connected display.
                if s.contains("-eDP-") || s.contains("-DSI-") {
                    return Some(ppi);
                }
                fallback_ppi.get_or_insert(ppi);
            }
        }
        if fallback_ppi.is_some() {
            return fallback_ppi;
        }
    }
    // Steam Deck LCD (7.0", 215 PPI) and OLED (7.4", 204 PPI) fallback when EDID is unavailable.
    is_steam_deck.then_some(210.0)
}

/// Format local wall-clock time as `HH:MM` and return seconds remaining until the next minute.
pub fn local_clock_hm() -> (String, u64) {
    #[cfg(target_os = "linux")]
    {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let t = unix as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
        if ok {
            let h = tm.tm_hour.clamp(0, 23);
            let m = tm.tm_min.clamp(0, 59);
            let s = tm.tm_sec.clamp(0, 59) as u64;
            return (format!("{h:02}:{m:02}"), (60 - s).max(1));
        }
        // A failed conversion is not evidence of a local UTC timezone.
        return ("--:--".into(), 60);
    }
    #[cfg(windows)]
    {
        let mut st = windows_sys::Win32::Foundation::SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        unsafe {
            windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st);
        }
        let h = st.wHour.min(23);
        let m = st.wMinute.min(59);
        let s = u64::from(st.wSecond.min(59));
        return (format!("{h:02}:{m:02}"), (60 - s).max(1));
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let secs_in_day = unix % 86_400;
        let h = secs_in_day / 3600;
        let m = (secs_in_day % 3600) / 60;
        let s = secs_in_day % 60;
        (format!("{h:02}:{m:02}"), (60 - s).max(1))
    }
}

/// Parse an `HH:MM` clock string into minute of day (`0..1440`).
pub(crate) fn parse_hm_to_minute_of_day(clock_hm: &str) -> Option<u16> {
    let (h, m) = clock_hm.split_once(':')?;
    let hh: u16 = h.trim().parse().ok()?;
    let mm: u16 = m.trim().parse().ok()?;
    (hh < 24 && mm < 60).then_some(hh * 60 + mm)
}

/// Current local wall-clock minute of day (`0..1440`).
pub(crate) fn local_minute_of_day() -> u16 {
    let (hm, _) = local_clock_hm();
    parse_hm_to_minute_of_day(&hm).unwrap_or(0)
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_battery() -> Option<(u8, bool)> {
    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let mut best: Option<(u8, bool)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        if !kind.trim().eq_ignore_ascii_case("battery") {
            continue;
        }
        // Skip peripheral/controller batteries (they expose scope = Device).
        let scope = std::fs::read_to_string(path.join("scope")).unwrap_or_default();
        if scope.trim().eq_ignore_ascii_case("device") {
            continue;
        }
        if std::fs::read_to_string(path.join("present")).is_ok_and(|v| v.trim() == "0") {
            continue;
        }
        let Ok(cap_str) = std::fs::read_to_string(path.join("capacity")) else { continue };
        let status_str = std::fs::read_to_string(path.join("status")).unwrap_or_default();
        if let Some(parsed) = parse_battery_reading(&cap_str, &status_str) {
            best = Some(parsed);
            break;
        }
    }
    best
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_battery_reading(capacity: &str, status: &str) -> Option<(u8, bool)> {
    let pct = capacity.trim().parse::<u8>().ok().filter(|p| *p <= 100)?;
    let trimmed = status.trim();
    let charging = trimmed.eq_ignore_ascii_case("charging") || trimmed.eq_ignore_ascii_case("full");
    Some((pct, charging))
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_backlight() -> Option<(std::path::PathBuf, u8, bool)> {
    let entries = std::fs::read_dir("/sys/class/backlight").ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(cur) = std::fs::read_to_string(path.join("brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or(())
        else {
            continue;
        };
        let Ok(max) = std::fs::read_to_string(path.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or(())
        else {
            continue;
        };
        if max == 0 {
            continue;
        }
        let pct = scale_brightness_percent(cur, max);
        let direct_writable = std::fs::OpenOptions::new().write(true).open(path.join("brightness")).is_ok();
        let can_set = direct_writable || command_exists("brightnessctl");
        return Some((path, pct, can_set));
    }
    None
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_brightness(dir: Option<&std::path::Path>, percent: u8) {
    let clamped = percent.clamp(5, 100);
    if let Some(path) = dir
        && let Ok(max_s) = std::fs::read_to_string(path.join("max_brightness"))
        && let Ok(max) = max_s.trim().parse::<u64>()
        && max > 0
    {
        let raw = ((u64::from(clamped) * max) / 100).max(1).min(max);
        if std::fs::write(path.join("brightness"), raw.to_string()).is_ok() {
            return;
        }
    }
    let _ = std::process::Command::new("brightnessctl")
        .args(["set", &format!("{clamped}%")])
        .output();
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn scale_brightness_percent(current: u64, max: u64) -> u8 {
    if max == 0 {
        return 100;
    }
    let cur = u128::from(current.min(max));
    let max = u128::from(max);
    ((cur * 100 + max / 2) / max).min(100) as u8
}

#[cfg(target_os = "linux")]
fn command_exists(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file())
    })
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_volume() -> Option<(u8, bool)> {
    if let Ok(out) = std::process::Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
        && out.status.success()
        && let Some(parsed) = parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout))
    {
        return Some(parsed);
    }
    if let Ok(vol_out) = std::process::Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .output()
        && vol_out.status.success()
        && let Some(vol) = parse_pactl_volume(&String::from_utf8_lossy(&vol_out.stdout))
    {
        let muted = std::process::Command::new("pactl")
            .args(["get-sink-mute", "@DEFAULT_SINK@"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains("yes"));
        return Some((vol, muted));
    }
    None
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_volume(percent: u8) {
    let pct = percent.min(100);
    let ok = std::process::Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{pct}%")])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        if pct > 0 {
            let _ = std::process::Command::new("wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
                .status();
        }
        return;
    }
    let _ = std::process::Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{pct}%")])
        .status();
    if pct > 0 {
        let _ = std::process::Command::new("pactl")
            .args(["set-sink-mute", "@DEFAULT_SINK@", "0"])
            .status();
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_mute(muted: bool) {
    let val = if muted { "1" } else { "0" };
    let ok = std::process::Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SINK@", val])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = std::process::Command::new("pactl")
            .args(["set-sink-mute", "@DEFAULT_SINK@", val])
            .status();
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_read_mic_volume() -> Option<(u8, bool)> {
    if let Ok(out) = std::process::Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SOURCE@"])
        .output()
        && out.status.success()
        && let Some(parsed) = parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout))
    {
        return Some(parsed);
    }
    if let Ok(vol_out) = std::process::Command::new("pactl")
        .args(["get-source-volume", "@DEFAULT_SOURCE@"])
        .output()
        && vol_out.status.success()
        && let Some(vol) = parse_pactl_volume(&String::from_utf8_lossy(&vol_out.stdout))
    {
        let muted = std::process::Command::new("pactl")
            .args(["get-source-mute", "@DEFAULT_SOURCE@"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_pactl_mute(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or(false);
        return Some((vol, muted));
    }
    None
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn linux_set_mic_volume(percent: u8) {
    let pct = percent.min(100);
    let mute_flag = if pct == 0 { "1" } else { "0" };
    let ok = std::process::Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SOURCE@", &format!("{pct}%")])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        let _ = std::process::Command::new("wpctl")
            .args(["set-mute", "@DEFAULT_AUDIO_SOURCE@", mute_flag])
            .status();
        return;
    }
    let _ = std::process::Command::new("pactl")
        .args(["set-source-volume", "@DEFAULT_SOURCE@", &format!("{pct}%")])
        .status();
    let _ = std::process::Command::new("pactl")
        .args(["set-source-mute", "@DEFAULT_SOURCE@", mute_flag])
        .status();
}

/// Parse `wpctl get-volume @DEFAULT_AUDIO_SINK@` / `@DEFAULT_AUDIO_SOURCE@` output, e.g. `"Volume: 0.72 [MUTED]"`.
#[cfg(any(all(target_os = "linux", not(target_arch = "aarch64")), test))]
pub(crate) fn parse_wpctl_volume(output: &str) -> Option<(u8, bool)> {
    let line = output.lines().next()?.trim();
    let rest = line.strip_prefix("Volume:")?.trim();
    let mut parts = rest.split_whitespace();
    let ratio: f32 = parts.next()?.parse().ok()?;
    if !ratio.is_finite() || ratio < 0.0 {
        return None;
    }
    let pct = (ratio * 100.0).round().clamp(0.0, 100.0) as u8;
    let muted = rest.to_ascii_uppercase().contains("MUTED");
    Some((pct, muted))
}

/// Parse `pactl get-sink-volume` / `get-source-volume` output, e.g. `"Volume: front-left: 45875 /  70% / -9.3 dB"`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_pactl_volume(output: &str) -> Option<u8> {
    for token in output.split_whitespace() {
        if let Some(num) = token.strip_suffix('%')
            && let Ok(v) = num.parse::<u16>()
        {
            return Some(v.min(100) as u8);
        }
    }
    None
}

/// Parse `pactl get-sink-mute` / `get-source-mute` output (e.g. `"Mute: yes"` or `"Mute: no"`).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_pactl_mute(output: &str) -> Option<bool> {
    let line = output.lines().next()?.trim();
    let val = line.strip_prefix("Mute:")?.trim();
    if val.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if val.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

/// Toggle mute while preserving the exact prior non-zero volume percentage.
/// Returns `(new_muted, volume_to_restore)` where `volume_to_restore` is `Some(pct)`
/// when unmuting recovers a saved volume after the backend reported `0%` while muted.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
pub(crate) fn apply_mute_toggle(
    volume_percent: &mut Option<u8>,
    volume_muted: &mut bool,
    pre_mute_volume: &mut Option<u8>,
) -> (bool, Option<u8>) {
    if !*volume_muted {
        if let Some(pct) = *volume_percent
            && pct > 0
        {
            *pre_mute_volume = Some(pct.min(100));
        }
        *volume_muted = true;
        (true, None)
    } else {
        *volume_muted = false;
        let zero_or_missing = volume_percent.is_none_or(|v| v == 0);
        if zero_or_missing
            && let Some(prior) = *pre_mute_volume
        {
            let clamped = prior.min(100);
            *volume_percent = Some(clamped);
            return (false, Some(clamped));
        }
        (false, None)
    }
}

fn sanitize_audio_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(96)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn is_raw_audio_node_name(text: &str) -> bool {
    if text.is_empty() {
        return true;
    }
    let low = text.to_ascii_lowercase();
    low.starts_with("alsa_output.")
        || low.starts_with("alsa_input.")
        || low.starts_with("alsa_card.")
        || low.starts_with("bluez_output.")
        || low.starts_with("bluez_sink.")
        || low.starts_with("pipewire")
        || low.starts_with("auto_null")
        || low.starts_with("[out]")
        || low.contains("hifi__")
        || low.contains("__sink")
        || low.contains("platform-sound")
        || low.contains(".analog-")
        || low.contains(".hdmi-")
        || low.contains(".iec958-")
        || (!text.contains(' ') && (text.contains('_') || text.contains('.')))
}

fn has_dp_token(low: &str) -> bool {
    low.contains("displayport")
        || low.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
            tok == "dp"
                || (tok.starts_with("dp")
                    && tok.len() <= 4
                    && tok[2..].bytes().all(|b| b.is_ascii_digit()))
        })
}

fn is_generic_audio_desc(desc_low: &str) -> bool {
    matches!(
        desc_low,
        "speaker"
            | "speakers"
            | "built-in"
            | "built-in audio"
            | "built-in speaker"
            | "built-in speakers"
            | "internal speaker"
            | "internal speakers"
            | "built-in audio analog stereo"
            | "built-in audio digital stereo (hdmi)"
            | "headphones"
            | "headphone"
            | "headset"
            | "hdmi"
            | "displayport"
            | "hdmi / displayport"
            | "bluetooth"
            | "bluetooth audio"
            | "usb audio"
            | "dummy output"
            | "auto null"
    )
}

fn humanize_audio_fallback(node_name: &str) -> String {
    let mut s = node_name.trim();
    for prefix in ["alsa_output.", "alsa_input.", "alsa_card.", "bluez_output.", "bluez_sink."] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    for suffix in ["__sink", "_sink", ".sink", "-sink"] {
        if let Some(rest) = s.strip_suffix(suffix) {
            s = rest;
            break;
        }
    }
    let replaced: String = s
        .chars()
        .map(|c| if matches!(c, '_' | '.') { ' ' } else { c })
        .collect();
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Map raw ALSA/PipeWire sink names and descriptions to concise human-readable
/// localized device labels with a clean fallback.
pub(crate) fn friendly_audio_sink_name_for_lang(
    desc: Option<&str>,
    node_name: &str,
    lang: i18n::Lang,
) -> String {
    use crate::bigpicture::system::accessibility::label_for;
    let clean_desc = desc.map(sanitize_audio_label).unwrap_or_default();
    let clean_node = sanitize_audio_label(node_name);
    let desc_is_raw = is_raw_audio_node_name(&clean_desc);
    let desc_low = clean_desc.to_ascii_lowercase();
    let custom_desc = !desc_is_raw && !is_generic_audio_desc(&desc_low);

    // Preserve genuinely descriptive user-facing hardware names (e.g. "Sony WH-1000XM5").
    if custom_desc {
        return clean_desc;
    }

    let combined = format!("{clean_node} {clean_desc}").to_ascii_lowercase();

    if combined.contains("bluez")
        || combined.contains("bluetooth")
        || combined.contains("a2dp")
        || combined.contains("hfp")
        || combined.contains("hsp")
    {
        return label_for!(lang, t!("Bluetooth Audio")).to_owned();
    }
    if combined.contains("hdmi") || has_dp_token(&combined) {
        return "HDMI / DisplayPort".to_owned();
    }
    if combined.contains("headphone")
        || combined.contains("headset")
        || combined.contains("earpiece")
        || combined.contains("jack")
        || combined.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == "phones")
    {
        return label_for!(lang, t!("Headphones")).to_owned();
    }
    if combined.contains("usb") {
        return label_for!(lang, t!("USB Audio|audio_sink")).to_owned();
    }
    if combined.contains("auto_null")
        || combined.contains("dummy")
        || combined.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == "null")
    {
        return label_for!(lang, t!("Dummy Output")).to_owned();
    }
    if combined.contains("speaker")
        || combined.contains("internal")
        || combined.contains("built-in")
        || combined.contains("builtin")
        || combined.contains("platform-sound")
        || combined.contains("analog-stereo")
        || combined.contains("analog-output")
    {
        return label_for!(lang, t!("Built-in Speakers")).to_owned();
    }

    let fallback = if !clean_desc.is_empty() && !desc_is_raw {
        clean_desc
    } else {
        humanize_audio_fallback(&clean_node)
    };
    if fallback.is_empty() {
        label_for!(lang, t!("Audio Output")).to_owned()
    } else {
        fallback
    }
}

/// Map raw ALSA/PipeWire sink names using the currently active UI language.
pub(crate) fn friendly_audio_sink_name(desc: Option<&str>, node_name: &str) -> String {
    friendly_audio_sink_name_for_lang(desc, node_name, i18n::language())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wpctl_and_pactl_volumes() {
        assert_eq!(parse_wpctl_volume("Volume: 0.65\n"), Some((65, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.00 [MUTED]\n"), Some((0, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.25\n"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("bad"), None);

        let pactl = "Volume: front-left: 45875 /  70% / -9.30 dB,   front-right: 45875 /  70% / -9.30 dB";
        assert_eq!(parse_pactl_volume(pactl), Some(70));
        assert_eq!(parse_pactl_volume("Volume: 150%"), Some(100));
    }

    #[test]
    fn parses_battery_and_scales_brightness() {
        assert_eq!(parse_battery_reading("84\n", "Discharging\n"), Some((84, false)));
        assert_eq!(parse_battery_reading("100", "Full"), Some((100, true)));
        assert_eq!(parse_battery_reading("9", "Not charging"), Some((9, false)));
        assert_eq!(parse_battery_reading("255", "Charging"), None);
        assert_eq!(parse_battery_reading("42", "Charging"), Some((42, true)));
        assert_eq!(parse_battery_reading("nope", "Charging"), None);

        assert_eq!(scale_brightness_percent(500, 1000), 50);
        assert_eq!(scale_brightness_percent(0, 1000), 0);
        assert_eq!(scale_brightness_percent(1200, 1000), 100);
        assert_eq!(scale_brightness_percent(10, 0), 100);
    }

    #[test]
    fn parse_battery_reading_handles_full_charging_discharging_and_sysfs_whitespace() {
        // Plugged-in Full (any case / sysfs trailing newline or whitespace) maps to green charging state.
        assert_eq!(parse_battery_reading("100\n", "Full\n"), Some((100, true)));
        assert_eq!(parse_battery_reading(" 100 \r\n", "  full \r\n"), Some((100, true)));
        assert_eq!(parse_battery_reading("99", "\tFULL\n"), Some((99, true)));

        // Actively Charging maps to green charging state across case/whitespace variants.
        assert_eq!(parse_battery_reading("0\n", "Charging\n"), Some((0, true)));
        assert_eq!(parse_battery_reading(" 58 ", "  cHaRgInG\r\n"), Some((58, true)));

        // Discharging, Not charging, Unknown, empty, and unrecognized strings stay non-charging.
        for status in [
            "Discharging",
            "discharging\n",
            "  DISCHARGING \r\n",
            "Not charging",
            "Not charging\n",
            "Stopped",
            "Unknown\n",
            "",
            "   \n",
            "Fully charged",
        ] {
            assert_eq!(
                parse_battery_reading("100\n", status),
                Some((100, false)),
                "unexpected charging flag for status {status:?}"
            );
        }

        // Invalid or out-of-range capacities return None regardless of status.
        for bad_cap in ["101", "255", "-1", "", "  \n", "nan"] {
            assert_eq!(parse_battery_reading(bad_cap, "Full\n"), None);
            assert_eq!(parse_battery_reading(bad_cap, "Charging\n"), None);
        }
    }

    #[test]
    fn local_clock_formats_hm_and_bounds_minute_wait() {
        let (hm, wait) = local_clock_hm();
        assert_eq!(hm.len(), 5);
        assert_eq!(&hm[2..3], ":");
        assert!((1..=60).contains(&wait));
    }

    #[test]
    fn detects_steam_deck_dmi_os_release_and_overrides() {
        // LCD (Jupiter) and OLED (Galileo) via DMI even in KDE Desktop Mode
        assert!(detect_steam_deck_from(None, Some("Valve\n"), Some("Jupiter\n"), None, None, false, None));
        assert!(detect_steam_deck_from(None, Some("Valve"), None, Some("Galileo"), None, false, None));
        assert!(detect_steam_deck_from(None, Some("Valve"), None, None, Some("Steam Deck"), false, None));
        // Non-Valve vendor does not match Jupiter
        assert!(!detect_steam_deck_from(None, Some("ASUS"), Some("Jupiter"), None, None, false, None));
        // Gamescope session & SteamOS os-release
        assert!(detect_steam_deck_from(None, None, None, None, None, true, None));
        assert!(detect_steam_deck_from(None, None, None, None, None, false, Some("NAME=\"SteamOS\"\nID=steamos\n")));
        assert!(detect_steam_deck_from(None, None, None, None, None, false, Some("ID=bazzite\nVARIANT_ID=\"steamdeck\"\n")));
        assert!(!detect_steam_deck_from(None, Some("LENOVO"), Some("ThinkPad"), None, None, false, Some("ID=arch\n")));
        // Explicit env overrides win over hardware/session
        assert!(!detect_steam_deck_from(Some(false), Some("Valve"), Some("Jupiter"), None, None, true, Some("ID=steamos")));
        assert!(detect_steam_deck_from(Some(true), Some("LENOVO"), Some("ThinkPad"), None, None, false, None));
    }

    #[test]
    fn parses_linux_touchscreen_bitmasks() {
        // Direct multi-touch touchscreen: INPUT_PROP_DIRECT (bit 1 = 0x2), EV_ABS (bit 3 = 0x8), ABS_MT_POSITION_X (bit 53 = 0x20000000000000)
        assert!(parse_input_has_touchscreen("2", "b", "20000000000000", "0", 64));
        // Indirect touchpad (no INPUT_PROP_DIRECT)
        assert!(!parse_input_has_touchscreen("1", "b", "20000000000000", "0", 64));
        // Pen-only graphics tablet without MT (BTN_TOUCH = 330, BTN_TOOL_PEN = 320 -> word 5 = 0x401)
        assert!(!parse_input_has_touchscreen("2", "b", "3", "401 0 0 0 0 0", 64));
        // Single-touch direct screen without pen (BTN_TOUCH = 330 -> word 5 = 0x400)
        assert!(parse_input_has_touchscreen("2", "b", "3", "400 0 0 0 0 0", 64));
    }

    #[test]
    fn parses_steam_deck_edid_ppi() {
        let mut edid = [0u8; 128];
        edid[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        // Steam Deck LCD panel: 800x1280 portrait, 94mm x 151mm (~215.5 PPI)
        edid[54] = 1; // non-zero pixel clock
        let (pw, ph, mw, mh): (u16, u16, u16, u16) = (800, 1280, 94, 151);
        edid[56] = (pw & 0xFF) as u8;
        edid[58] = ((pw >> 4) & 0xF0) as u8;
        edid[59] = (ph & 0xFF) as u8;
        edid[61] = ((ph >> 4) & 0xF0) as u8;
        edid[66] = (mw & 0xFF) as u8;
        edid[67] = (mh & 0xFF) as u8;
        edid[68] = (((mw >> 4) & 0xF0) | ((mh >> 8) & 0x0F)) as u8;
        let ppi = parse_edid_ppi(&edid).expect("valid Deck EDID");
        assert!((214.0..=217.0).contains(&ppi), "unexpected ppi {ppi}");

        // Invalid header rejected
        edid[0] = 0xFF;
        assert!(parse_edid_ppi(&edid).is_none());
    }

    #[test]
    fn s01_volume_and_brightness_clamping_and_malformed_input_fallbacks() {
        // Malformed / non-finite / negative wpctl readings fall back cleanly to None.
        assert_eq!(parse_wpctl_volume("Volume: NaN\n"), None);
        assert_eq!(parse_wpctl_volume("Volume: inf\n"), None);
        assert_eq!(parse_wpctl_volume("Volume: -0.25\n"), None);
        assert_eq!(parse_wpctl_volume(""), None);
        // Valid readings clamp to 0..=100 and preserve mute.
        assert_eq!(parse_wpctl_volume("Volume: 0.00"), Some((0, false)));
        assert_eq!(parse_wpctl_volume("Volume: 1.85 [MUTED]"), Some((100, true)));

        // pactl parsing clamps to 0..=100 and rejects missing percentages.
        assert_eq!(parse_pactl_volume("Volume: front-left: 0 / 0%"), Some(0));
        assert_eq!(parse_pactl_volume("Volume: front-left: 99999 / 250%"), Some(100));
        assert_eq!(parse_pactl_volume("Volume: invalid"), None);
        assert_eq!(parse_pactl_volume(""), None);

        // Brightness scaling is overflow-safe and handles zero/extreme max values.
        assert_eq!(scale_brightness_percent(0, 100), 0);
        assert_eq!(scale_brightness_percent(u64::MAX, u64::MAX), 100);
        assert_eq!(scale_brightness_percent(u64::MAX / 2, u64::MAX), 50);
        assert_eq!(scale_brightness_percent(0, 0), 100);
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn s01_legacy_monitor_clamps_volume_and_enforces_brightness_min_floor() {
        let mut monitor = SystemMonitor::default();
        // Brightness never goes below the 5% safe floor or above 100%.
        monitor.set_brightness(0, None);
        assert_eq!(monitor.brightness_percent, Some(5));
        monitor.set_brightness(4, None);
        assert_eq!(monitor.brightness_percent, Some(5));
        monitor.set_brightness(42, None);
        assert_eq!(monitor.brightness_percent, Some(42));
        monitor.set_brightness(255, None);
        assert_eq!(monitor.brightness_percent, Some(100));

        // Volume clamps cleanly to 0..=100 and mute toggles without panicking.
        monitor.set_volume(200, None);
        assert_eq!(monitor.audio.lock().unwrap().volume_percent, Some(100));
        assert!(!monitor.audio.lock().unwrap().volume_muted);
        monitor.toggle_mute(None);
        assert!(monitor.audio.lock().unwrap().volume_muted);
        monitor.set_volume(0, None);
        assert_eq!(monitor.audio.lock().unwrap().volume_percent, Some(0));
        assert!(monitor.audio.lock().unwrap().volume_muted);
        monitor.set_volume(30, None);
        assert_eq!(monitor.audio.lock().unwrap().volume_percent, Some(30));
        assert!(!monitor.audio.lock().unwrap().volume_muted);
    }

    #[test]
    fn audio_sink_classifier_localizes_the_label_not_the_hardware_name() {
        use i18n::Lang::*;
        for (lang, bluetooth, usb, phones, dummy, fallback) in [
            (Spanish, "Audio Bluetooth", "Audio USB", "Auriculares", "Salida virtual", "Salida de audio"),
            (French, "Audio Bluetooth", "Audio USB", "Casque", "Sortie virtuelle", "Sortie audio"),
            (Russian, "Аудио по Bluetooth", "USB-аудио", "Наушники", "Виртуальный выход", "Аудиовыход"),
        ] {
            let label = |node| friendly_audio_sink_name_for_lang(None, node, lang);
            assert_eq!(label("bluez_output.test"), bluetooth);
            assert_eq!(label("alsa_output.usb-DAC"), usb);
            assert_eq!(label("alsa_output.headphones"), phones);
            assert_eq!(label("auto_null"), dummy);
            assert_eq!(label(""), fallback);
            assert_eq!(friendly_audio_sink_name_for_lang(Some("Studio DAC"), "usb", lang), "Studio DAC");
        }
    }

    #[test]
    fn s01_friendly_audio_sink_naming_maps_raw_pipewire_alsa_and_fallbacks() {
        let zh = i18n::Lang::SimplifiedChinese;
        let en = i18n::Lang::English;

        // Raw ALSA/PipeWire UCM node names map to concise Chinese/English labels.
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__Speaker__sink", zh),
            "内置扬声器"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__Speaker__sink", en),
            "Built-in Speakers"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(
                Some("alsa_output.platform-sound.HiFi__Headphones__sink"),
                "alsa_output.platform-sound.HiFi__Headphones__sink",
                zh
            ),
            "耳机"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__Headphones__sink", en),
            "Headphones"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.pci-0000_04_00.1.hdmi-stereo", zh),
            "HDMI / DisplayPort"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.platform-sound.HiFi__DP__sink", en),
            "HDMI / DisplayPort"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "bluez_output.AA_BB_CC_DD_EE_FF.1", zh),
            "蓝牙音频"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "bluez_output.AA_BB_CC_DD_EE_FF.1", en),
            "Bluetooth Audio"
        );
        assert_eq!(
            friendly_audio_sink_name_for_lang(None, "alsa_output.usb-Generic_DAC_00-00.analog-stereo", zh),
            "USB 音频"
        );

        // Descriptive custom hardware names are preserved (with control/bidi chars stripped).
        assert_eq!(
            friendly_audio_sink_name_for_lang(
                Some("Sony WH-1000XM5\u{202e}\n"),
                "bluez_output.AA_BB_CC_DD_EE_FF.1",
                zh
            ),
            "Sony WH-1000XM5"
        );

        // Clean fallbacks for unrecognized or empty node names.
        assert_eq!(friendly_audio_sink_name_for_lang(None, "alsa_output.custom_dac_sink", en), "custom dac");
        assert_eq!(friendly_audio_sink_name_for_lang(None, "", zh), "音频输出");
        assert_eq!(friendly_audio_sink_name_for_lang(None, "", en), "Audio Output");
    }

    #[test]
    fn exact_volume_roundtrips_all_levels_after_backend_zero_or_unknown() {
        for original in 1..=100 {
            for while_muted in [None, Some(0)] {
                let (mut level, mut muted, mut prior) = (Some(original), false, None);
                assert_eq!(apply_mute_toggle(&mut level, &mut muted, &mut prior), (true, None));
                level = while_muted;
                assert_eq!(apply_mute_toggle(&mut level, &mut muted, &mut prior), (false, Some(original)));
                assert_eq!(level, Some(original));
                assert!(!muted);
            }
        }
    }

    #[test]
    fn s01_mute_unmute_preserves_exact_prior_volume_percentage() {
        let mut vol = Some(67u8);
        let mut muted = false;
        let mut prior = None;

        // Mute preserves 67% and records it as prior.
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (true, None));
        assert!(muted);
        assert_eq!(vol, Some(67));
        assert_eq!(prior, Some(67));

        // Unmute keeps exact 67%.
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (false, None));
        assert!(!muted);
        assert_eq!(vol, Some(67));

        // If backend reports 0% while muted, unmuting restores the exact prior 67%.
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (true, None));
        vol = Some(0);
        assert_eq!(apply_mute_toggle(&mut vol, &mut muted, &mut prior), (false, Some(67)));
        assert!(!muted);
        assert_eq!(vol, Some(67));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn s01_monitor_toggle_mute_preserves_and_restores_exact_prior_volume() {
        let mut monitor = SystemMonitor::default();
        monitor.set_volume(73, None);
        monitor.toggle_mute(None);
        {
            let audio = monitor.audio.lock().unwrap();
            assert!(audio.volume_muted);
            assert_eq!(audio.volume_percent, Some(73));
            assert_eq!(audio.pre_mute_volume, Some(73));
        }
        // Simulate a backend reporting 0% while muted; unmute must restore exact 73%.
        monitor.audio.lock().unwrap().volume_percent = Some(0);
        monitor.toggle_mute(None);
        {
            let audio = monitor.audio.lock().unwrap();
            assert!(!audio.volume_muted);
            assert_eq!(audio.volume_percent, Some(73));
        }
    }

    #[test]
    fn mic_source_parsers_handle_wpctl_pactl_muted_clamped_and_unavailable() {
        assert_eq!(parse_wpctl_volume("Volume: 0.64\n"), Some((64, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.64 [MUTED]\n"), Some((64, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.35\n"), Some((100, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.00 [MUTED]\n"), Some((0, true)));
        assert_eq!(parse_wpctl_volume("Node not found\n"), None);

        assert_eq!(
            parse_pactl_volume("Volume: mono: 52429 /  80% / -5.81 dB\n"),
            Some(80)
        );
        assert_eq!(
            parse_pactl_volume("Volume: front-left: 98304 / 150% / 10.57 dB\n"),
            Some(100)
        );
        assert_eq!(parse_pactl_volume("Connection failure: Connection refused\n"), None);

        assert_eq!(parse_pactl_mute("Mute: yes\n"), Some(true));
        assert_eq!(parse_pactl_mute("Mute: no\n"), Some(false));
        assert_eq!(parse_pactl_mute("Mute: maybe\n"), None);
        assert_eq!(parse_pactl_mute(""), None);
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn default_system_status_has_no_fabricated_mic_level() {
        let mut monitor = SystemMonitor::default();
        let status = monitor.snapshot(false, None);
        assert_eq!(status.mic_volume_percent, None);
        assert!(!status.mic_muted);
        assert!(!status.can_set_mic);
    }
}
