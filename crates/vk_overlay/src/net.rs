//! Loopback TCP client for Aurora's in-game overlay protocol.
//! Connects to `127.0.0.1:<AURORA_OVERLAY_PORT>` with `AURORA_OVERLAY_TOKEN`
//! once the first game swapchain presents.

use crate::wire::{FromGame, Input, MOD_SHIFT, Mesh, TexSet, ToGame};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

const DEFAULT_OVERLAY_MODS: u8 = MOD_SHIFT;
const DEFAULT_OVERLAY_VK: u32 = 0x09; // VK_TAB
const DEFAULT_SHOT_MODS: u8 = 0;
const DEFAULT_SHOT_VK: u32 = 0x7B; // VK_F12

/// Parse `"<mods>:<vk>"` hotkey env format, falling back cleanly.
pub fn parse_hotkey_env(s: Option<&str>, default: (u8, u32)) -> (u8, u32) {
    let Some(raw) = s else { return default };
    let Some((m, k)) = raw.split_once(':') else { return default };
    match (m.trim().parse::<u8>(), k.trim().parse::<u32>()) {
        (Ok(mods), Ok(vk)) if vk != 0 => (mods & 0x07, vk),
        _ => default,
    }
}

/// Texture operation queued for the Vulkan render thread.
pub enum TexOp {
    ClearAll,
    Set(TexSet),
    Free(u64),
}

struct TexState {
    ops: Vec<TexOp>,
    /// CPU-side mirror of every live texture so a newly created swapchain
    /// renderer (or an overflow resync) can replay the exact live texture set.
    shadow: HashMap<u64, TexSet>,
    resync: bool,
}

/// Per authenticated connection and Wayland swapchain, never per app-name.
#[derive(Clone, Copy)]
struct AcceptedPresent {
    sequence: u64,
    accepted_at: Instant,
    included_overlay_draw: bool,
}

#[derive(Default)]
struct PresentWindow {
    source: Option<(u64, u64)>,
    start: Option<Instant>,
    frames: u32,
    last: Option<AcceptedPresent>,
}

impl PresentWindow {
    fn observe(&mut self, source: (u64, u64), at: Instant, drew_overlay: bool) -> Option<u32> {
        if self.source != Some(source) {
            self.source = Some(source);
            self.start = Some(at);
            self.frames = 0;
            self.last = None;
        } else if self.last.is_some_and(|p| at.checked_duration_since(p.accepted_at)
            .is_none_or(|age| age > Duration::from_secs(2)))
        {
            self.start = Some(at);
            self.frames = 0;
        }
        let sequence = self.last.map_or(1, |p| p.sequence.saturating_add(1));
        self.last = Some(AcceptedPresent { sequence, accepted_at: at, included_overlay_draw: drew_overlay });
        self.frames = self.frames.saturating_add(1);
        let elapsed = at.checked_duration_since(self.start?)?;
        if elapsed < Duration::from_secs(1) { return None; }
        let fps = (f64::from(self.frames.saturating_sub(1)) / elapsed.as_secs_f64()).round() as u32;
        self.frames = 1;
        self.start = Some(at);
        (fps > 0).then_some(fps)
    }
}

/// Latest overlay frame received from Aurora.
pub struct Frame {
    pub pixels_per_point: f32,
    pub meshes: Vec<Mesh>,
}

/// Shared state between the TCP threads, the X11 input thread, and `vkQueuePresentKHR`.
pub struct Shared {
    pub open: AtomicBool,
    pub open_cv: (Mutex<bool>, Condvar),
    tex: Mutex<TexState>,
    pub frame: Mutex<Option<Arc<Frame>>>,
    pub size: Mutex<(u32, u32)>,
    shot_requested: AtomicBool,
    overlay_mods: AtomicU8,
    overlay_vk: AtomicU32,
    shot_mods: AtomicU8,
    shot_vk: AtomicU32,
    out_tx: Mutex<Option<mpsc::Sender<FromGame>>>,
    connection_generation: AtomicU64,
    present_connected: AtomicBool,
    present_window: Mutex<PresentWindow>,
    started: AtomicBool,
    shutdown: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        let ov = parse_hotkey_env(std::env::var("AURORA_OVERLAY_HOTKEY").ok().as_deref(), (DEFAULT_OVERLAY_MODS, DEFAULT_OVERLAY_VK));
        let sh = parse_hotkey_env(std::env::var("AURORA_SCREENSHOT_KEY").ok().as_deref(), (DEFAULT_SHOT_MODS, DEFAULT_SHOT_VK));
        Self {
            open: AtomicBool::new(false),
            open_cv: (Mutex::new(false), Condvar::new()),
            tex: Mutex::new(TexState {
                ops: Vec::new(),
                shadow: HashMap::new(),
                resync: false,
            }),
            frame: Mutex::new(None),
            size: Mutex::new((0, 0)),
            shot_requested: AtomicBool::new(false),
            overlay_mods: AtomicU8::new(ov.0),
            overlay_vk: AtomicU32::new(ov.1),
            shot_mods: AtomicU8::new(sh.0),
            shot_vk: AtomicU32::new(sh.1),
            out_tx: Mutex::new(None),
            connection_generation: AtomicU64::new(0),
            present_connected: AtomicBool::new(false),
            present_window: Mutex::new(PresentWindow::default()),
            started: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub fn set_open_local(&self, open: bool) {
        let prev = self.open.swap(open, Ordering::SeqCst);
        if prev != open {
            if let Ok(mut g) = self.open_cv.0.lock() {
                *g = open;
                self.open_cv.1.notify_all();
            }
        }
    }

    /// Notify Aurora that the user opened or closed the overlay.
    pub fn notify_opened(&self, open: bool) {
        self.set_open_local(open);
        self.send(FromGame::Opened(open));
    }

    pub fn overlay_hotkey(&self) -> (u8, u32) {
        (self.overlay_mods.load(Ordering::Relaxed), self.overlay_vk.load(Ordering::Relaxed))
    }

    pub fn screenshot_hotkey(&self) -> (u8, u32) {
        (self.shot_mods.load(Ordering::Relaxed), self.shot_vk.load(Ordering::Relaxed))
    }

    pub fn set_hotkeys(&self, overlay_mods: u8, overlay_vk: u32, shot_mods: u8, shot_vk: u32) {
        if overlay_vk != 0 {
            self.overlay_mods.store(overlay_mods & 0x07, Ordering::Relaxed);
            self.overlay_vk.store(overlay_vk, Ordering::Relaxed);
        }
        if shot_vk != 0 {
            self.shot_mods.store(shot_mods & 0x07, Ordering::Relaxed);
            self.shot_vk.store(shot_vk, Ordering::Relaxed);
        }
    }

    pub fn request_screenshot(&self) {
        self.shot_requested.store(true, Ordering::Release);
    }

    pub fn take_screenshot_request(&self) -> bool {
        self.shot_requested.swap(false, Ordering::AcqRel)
    }

    pub fn send(&self, msg: FromGame) {
        if let Ok(g) = self.out_tx.lock() {
            if let Some(tx) = g.as_ref() {
                let _ = tx.send(msg);
            }
        }
    }

    pub(crate) fn connection_generation(&self) -> u64 {
        if self.present_connected.load(Ordering::Acquire) {
            self.connection_generation.load(Ordering::Acquire)
        } else { 0 }
    }

    pub(crate) fn accepted_wayland_present(&self, generation: u64, chain: u64, drew_overlay: bool) {
        if generation == 0 || generation != self.connection_generation() { return; }
        let fps = {
            let Ok(mut window) = self.present_window.lock() else { return };
            if generation != self.connection_generation() { return; }
            window.observe((generation, chain), Instant::now(), drew_overlay)
        };
        if let Some(fps) = fps && let Ok(tx) = self.out_tx.lock()
            && generation == self.connection_generation() && let Some(tx) = tx.as_ref()
        {
            // The legacy field carries FPS only, not flags or sequences.
            let _ = tx.send(FromGame::Fps(fps));
        }
    }

    /// Accepted by the presentation API, not a physical scanout receipt.
    #[allow(dead_code)]
    pub(crate) fn accepted_present_readback(&self, generation: u64, chain: u64)
        -> Option<(u64, Duration, bool)>
    {
        let window = self.present_window.lock().ok()?;
        let last = window.last?;
        let age = Instant::now().checked_duration_since(last.accepted_at)?;
        (generation != 0 && generation == self.connection_generation()
            && window.source == Some((generation, chain)) && age < Duration::from_millis(1500))
            .then_some((last.sequence, age, last.included_overlay_draw))
    }

    pub fn send_input(&self, modifiers: u8, events: Vec<Input>) {
        if !events.is_empty() {
            self.send(FromGame::Input { modifiers, events });
        }
    }

    /// Stream an RGB screenshot frame cleanly under the 64 KiB wire limit.
    /// Holds `out_tx` across the whole Start/Chunk/End sequence so concurrent
    /// swapchains cannot interleave screenshot chunks.
    pub fn send_screenshot_rgb(&self, width: u32, height: u32, rgb: Vec<u8>) {
        if let Ok(g) = self.out_tx.lock() {
            if let Some(tx) = g.as_ref() {
                if tx.send(FromGame::ScreenshotStart { width, height }).is_err() {
                    return;
                }
                for chunk in rgb.chunks(32 * 1024) {
                    if tx.send(FromGame::ScreenshotChunk(chunk.to_vec())).is_err() {
                        return;
                    }
                }
                let _ = tx.send(FromGame::ScreenshotEnd);
            }
        }
    }

    pub fn update_size(&self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let changed = {
            let mut g = self.size.lock().unwrap_or_else(|e| e.into_inner());
            if *g != (width, height) {
                *g = (width, height);
                true
            } else {
                false
            }
        };
        if !self.is_shutdown() && !self.started.swap(true, Ordering::SeqCst) {
            start_client();
        } else if changed {
            self.send(FromGame::Resize { width, height });
        }
    }

    pub fn drain_tex_ops(&self) -> Vec<TexOp> {
        let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
        if st.resync {
            st.resync = false;
            st.ops.clear();
            let mut out = Vec::with_capacity(st.shadow.len() + 1);
            out.push(TexOp::ClearAll);
            out.extend(st.shadow.values().cloned().map(TexOp::Set));
            return out;
        }
        std::mem::take(&mut st.ops)
    }

    /// Snapshot all live textures so a freshly created `OverlayRenderer`
    /// (after swapchain creation/recreation) gets the font atlas and images.
    pub fn snapshot_tex_ops(&self) -> Vec<TexOp> {
        let st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(st.shadow.len() + 1);
        out.push(TexOp::ClearAll);
        out.extend(st.shadow.values().cloned().map(TexOp::Set));
        out
    }

    /// Atomically update the CPU texture shadow and queue (or trigger resync)
    /// under one lock so consumers never see reordered versions across a resync.
    fn apply_and_queue_tex_ops(&self, set: Vec<TexSet>, free: Vec<u64>) {
        const MAX_SHADOW_TEXTURES: usize = 256;
        const MAX_SHADOW_BYTES: usize = 128 << 20;
        const MAX_PENDING_TEX_OPS: usize = 512;
        const MAX_PENDING_TEX_BYTES: usize = 64 << 20;

        let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
        for id in &free {
            st.shadow.remove(id);
        }
        let mut shadow_bytes: usize = st.shadow.values().map(|t| t.rgba.len()).sum();
        for ts in &set {
            let Some(expected) = (ts.size[0] as usize)
                .checked_mul(ts.size[1] as usize)
                .and_then(|px| px.checked_mul(4))
            else {
                continue;
            };
            if ts.size[0] == 0 || ts.size[1] == 0 || ts.rgba.len() != expected {
                continue;
            }
            match ts.pos {
                None => {
                    let prev_bytes = st.shadow.get(&ts.id).map_or(0, |t| t.rgba.len());
                    let next_total = shadow_bytes.saturating_sub(prev_bytes).saturating_add(ts.rgba.len());
                    if (st.shadow.contains_key(&ts.id) || st.shadow.len() < MAX_SHADOW_TEXTURES) && next_total <= MAX_SHADOW_BYTES {
                        st.shadow.insert(ts.id, ts.clone());
                        shadow_bytes = next_total;
                    } else {
                        // Shadow budget exceeded: remove any stale copy of this id so
                        // a later resync never resurrects an older version.
                        if let Some(old) = st.shadow.remove(&ts.id) {
                            shadow_bytes = shadow_bytes.saturating_sub(old.rgba.len());
                        }
                    }
                }
                Some([px, py]) => {
                    if let Some(dst) = st.shadow.get_mut(&ts.id) {
                        let dw = dst.size[0] as usize;
                        let dh = dst.size[1] as usize;
                        let sw = ts.size[0] as usize;
                        let sh = ts.size[1] as usize;
                        let px = px as usize;
                        let py = py as usize;
                        let in_bounds = px.checked_add(sw).is_some_and(|x| x <= dw)
                            && py.checked_add(sh).is_some_and(|y| y <= dh)
                            && dw.checked_mul(dh).and_then(|n| n.checked_mul(4)) == Some(dst.rgba.len());
                        if in_bounds {
                            let row_bytes = sw * 4;
                            for row in 0..sh {
                                let src_off = row * row_bytes;
                                let dst_off = ((py + row) * dw + px) * 4;
                                dst.rgba[dst_off..dst_off + row_bytes].copy_from_slice(&ts.rgba[src_off..src_off + row_bytes]);
                            }
                        }
                    }
                }
            }
        }

        if st.resync {
            return;
        }
        for t in set {
            if t.pos.is_none() {
                let id = t.id;
                st.ops.retain(|op| match op {
                    TexOp::Set(prev) => prev.id != id,
                    TexOp::Free(prev_id) => *prev_id != id,
                    TexOp::ClearAll => true,
                });
            }
            st.ops.push(TexOp::Set(t));
        }
        for id in free {
            st.ops.retain(|op| match op {
                TexOp::Set(prev) => prev.id != id,
                TexOp::Free(prev_id) => *prev_id != id,
                TexOp::ClearAll => true,
            });
            st.ops.push(TexOp::Free(id));
        }
        let pending_bytes: usize = st
            .ops
            .iter()
            .map(|op| match op {
                TexOp::Set(t) => t.rgba.len(),
                TexOp::Free(_) | TexOp::ClearAll => 0,
            })
            .sum();
        if st.ops.len() > MAX_PENDING_TEX_OPS || pending_bytes > MAX_PENDING_TEX_BYTES {
            st.ops.clear();
            st.resync = true;
        }
    }

    pub fn current_frame(&self) -> Option<Arc<Frame>> {
        self.frame.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Clear transient overlay state on disconnect/reconnect so a new session
    /// or swapchain never inherits stale frames, pending screenshot requests,
    /// or half-uploaded texture atlases.
    pub(crate) fn reset_connection_state(&self) {
        self.present_connected.store(false, Ordering::Release);
        self.connection_generation.fetch_add(1, Ordering::AcqRel);
        *self.present_window.lock().unwrap_or_else(|e| e.into_inner()) = PresentWindow::default();
        self.set_open_local(false);
        self.shot_requested.store(false, Ordering::Release);
        *self.frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
        {
            let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
            let had_textures = !st.shadow.is_empty() || !st.ops.is_empty() || st.resync;
            st.shadow.clear();
            st.ops.clear();
            st.resync = false;
            if had_textures {
                st.ops.push(TexOp::ClearAll);
            }
        }
        *self.out_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Cleanly release overlay state when the last Vulkan instance shuts down.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.present_connected.store(false, Ordering::Release);
        self.connection_generation.fetch_add(1, Ordering::AcqRel);
        *self.present_window.lock().unwrap_or_else(|e| e.into_inner()) = PresentWindow::default();
        self.set_open_local(false);
        self.shot_requested.store(false, Ordering::Release);
        *self.frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
        {
            let mut st = self.tex.lock().unwrap_or_else(|e| e.into_inner());
            st.ops.clear();
            st.shadow.clear();
            st.resync = false;
        }
        *self.out_tx.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

static SHARED: OnceLock<Shared> = OnceLock::new();

pub fn shared() -> &'static Shared {
    SHARED.get_or_init(Shared::new)
}

#[cfg(test)]
thread_local! {
    static TEST_ENABLED_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) struct TestEnabledGuard(Option<bool>);

#[cfg(test)]
impl Drop for TestEnabledGuard {
    fn drop(&mut self) {
        TEST_ENABLED_OVERRIDE.with(|c| c.set(self.0));
    }
}

#[cfg(test)]
pub(crate) fn set_enabled_for_test(enabled: bool) -> TestEnabledGuard {
    let prev = TEST_ENABLED_OVERRIDE.with(|c| c.replace(Some(enabled)));
    TestEnabledGuard(prev)
}

/// Returns true if the Aurora Vulkan overlay env vars are present and enabled.
/// Cached once per process so `vkQueuePresentKHR` avoids per-frame env lookups.
pub fn is_enabled() -> bool {
    #[cfg(test)]
    if let Some(override_val) = TEST_ENABLED_OVERRIDE.with(|c| c.get()) {
        return override_val;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("DISABLE_AURORA_OVERLAY").is_some_and(|v| v == "1") {
            return false;
        }
        std::env::var_os("AURORA_VK_OVERLAY").is_some_and(|v| v == "1")
            && std::env::var("AURORA_OVERLAY_PORT").ok().and_then(|s| s.parse::<u16>().ok()).is_some()
            && std::env::var_os("AURORA_OVERLAY_TOKEN").is_some_and(|t| !t.is_empty())
    })
}

fn start_client() {
    let Some(port) = std::env::var("AURORA_OVERLAY_PORT").ok().and_then(|s| s.parse::<u16>().ok()) else {
        return;
    };
    let Some(token) = std::env::var("AURORA_OVERLAY_TOKEN").ok().filter(|t| !t.is_empty()) else {
        return;
    };

    let _ = std::thread::Builder::new().name("aurora-vk-overlay-net".into()).spawn(move || {
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        while !shared().is_shutdown() {
            let stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                Ok(s) => s,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let _ = stream.set_read_timeout(None);
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

            let mut reader = match stream.try_clone() {
                Ok(s) => s,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            let mut writer = stream;

            // Clear any stale screenshot requests or texture queues accumulated
            // while disconnected before starting a fresh session handshake.
            shared().reset_connection_state();

            let (width, height) = *shared().size.lock().unwrap_or_else(|e| e.into_inner());
            let (tx, rx) = mpsc::channel::<FromGame>();
            let hello = FromGame::Hello { token: token.clone(), pid: std::process::id(), width: width.max(128), height: height.max(128) };
            if crate::wire::write_message(&mut writer, &hello.encode()).is_err() {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            *shared().out_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
            shared().present_connected.store(true, Ordering::Release);

            let tx_join = std::thread::Builder::new().name("aurora-vk-overlay-tx".into()).spawn(move || {
                while let Ok(msg) = rx.recv() {
                    if crate::wire::write_message(&mut writer, &msg.encode()).is_err() {
                        break;
                    }
                }
            });

            while !shared().is_shutdown() {
                let Ok(body) = crate::wire::read_message(&mut reader) else {
                    break;
                };
                let Ok(msg) = ToGame::decode(&body) else {
                    break;
                };
                match msg {
                    ToGame::SetOpen(open) => {
                        shared().set_open_local(open);
                    }
                    ToGame::Config { overlay_mods, overlay_vk, shot_mods, shot_vk } => {
                        shared().set_hotkeys(overlay_mods, overlay_vk, shot_mods, shot_vk);
                    }
                    ToGame::TakeScreenshot => {
                        shared().request_screenshot();
                    }
                    ToGame::Frame { pixels_per_point, cursor: _, set, free, meshes } => {
                        if !set.is_empty() || !free.is_empty() {
                            shared().apply_and_queue_tex_ops(set, free);
                        }
                        let frame = if meshes.is_empty() {
                            None
                        } else {
                            Some(Arc::new(Frame { pixels_per_point, meshes }))
                        };
                        *shared().frame.lock().unwrap_or_else(|e| e.into_inner()) = frame;
                    }
                }
            }

            // Disconnected: release grabs, pending screenshots, stale frames,
            // and texture shadow/queues before any reconnect attempt.
            shared().reset_connection_state();
            if let Ok(h) = tx_join {
                let _ = h.join();
            }
            if !shared().is_shutdown() {
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uiw15_native_present_window_separates_chain_connection_and_overlay() {
        let now = Instant::now();
        let mut window = PresentWindow::default();
        assert_eq!(window.observe((1, 10), now, true), None);
        assert!(window.last.unwrap().included_overlay_draw);
        assert_eq!(window.observe((1, 10), now + Duration::from_secs(1), false), Some(1));
        assert_eq!(window.last.unwrap().sequence, 2);
        assert!(!window.last.unwrap().included_overlay_draw);
        for source in [(1, 11), (2, 11)] {
            assert_eq!(window.observe(source, now + Duration::from_secs(2), false), None);
            assert_eq!(window.last.unwrap().sequence, 1);
        }
        assert_eq!(window.observe((2, 11), now + Duration::from_secs(5), true), None);
        assert_eq!(window.last.unwrap().sequence, 2);
    }

    fn sample_tex(id: u64, rgba: Vec<u8>) -> TexSet {
        TexSet {
            id,
            pos: None,
            size: [1, 1],
            linear: true,
            rgba,
        }
    }

    #[test]
    fn reconnect_reset_clears_stale_textures_frame_and_screenshot_request() {
        let s = Shared::new();
        s.set_open_local(true);
        s.request_screenshot();
        *s.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Frame {
            pixels_per_point: 1.0,
            meshes: Vec::new(),
        }));
        s.apply_and_queue_tex_ops(vec![sample_tex(0, vec![1, 2, 3, 255])], vec![]);

        // Disconnect / reconnect reset must clear all transient state and queue
        // a single ClearAll so any live swapchain drops old GPU textures.
        s.reset_connection_state();
        assert!(!s.is_open());
        assert!(!s.take_screenshot_request());
        assert!(s.current_frame().is_none());

        // Snapshot for a newly created swapchain must not inherit old textures.
        let snap = s.snapshot_tex_ops();
        assert_eq!(snap.len(), 1);
        assert!(matches!(snap[0], TexOp::ClearAll));

        // Live swapchain drains the single ClearAll, then sees an empty queue.
        let drained = s.drain_tex_ops();
        assert_eq!(drained.len(), 1);
        assert!(matches!(drained[0], TexOp::ClearAll));
        assert!(s.drain_tex_ops().is_empty());

        // Fresh textures uploaded after reconnect populate the snapshot cleanly.
        s.apply_and_queue_tex_ops(vec![sample_tex(2, vec![9, 8, 7, 255])], vec![]);
        let snap_after = s.snapshot_tex_ops();
        assert_eq!(snap_after.len(), 2);
        assert!(matches!(snap_after[0], TexOp::ClearAll));
        assert!(matches!(&snap_after[1], TexOp::Set(t) if t.id == 2 && t.rgba == [9, 8, 7, 255]));
    }

    #[test]
    fn shutdown_clears_all_overlay_state() {
        let s = Shared::new();
        s.set_open_local(true);
        s.request_screenshot();
        *s.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Frame {
            pixels_per_point: 1.0,
            meshes: Vec::new(),
        }));
        s.apply_and_queue_tex_ops(vec![sample_tex(1, vec![4, 5, 6, 255])], vec![]);

        s.shutdown();
        assert!(s.is_shutdown());
        assert!(!s.is_open());
        assert!(!s.take_screenshot_request());
        assert!(s.current_frame().is_none());
        assert!(s.drain_tex_ops().is_empty());
        let snap = s.snapshot_tex_ops();
        assert_eq!(snap.len(), 1);
        assert!(matches!(snap[0], TexOp::ClearAll));
    }
}
