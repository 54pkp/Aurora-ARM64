//! The overlay drawn inside the game (see `crates/steamclient/src/overlay`).
//!
//! When a game we started draws the overlay itself, its DLL connects over a
//! pipe. We run the overlay's UI (the same code as the window overlay in
//! `overlay.rs`) in a separate egui context with the game's mouse and
//! keyboard as input, and send the resulting triangles and textures back for
//! the DLL to draw on top of the game's frames.

use client::ingame::Conn;
use client::ingame::wire::{self, FromGame, Input, ToGame};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};
use model::AppId;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct PollResult {
    pub alive: bool,
    pub opened: Option<bool>,
    pub fps: Option<u32>,
    pub screenshot_saved: Option<bool>,
    pub screenshot_rgb: Option<(u32, u32, Vec<u8>)>,
}

const MAX_SCREENSHOT_BYTES: usize = 64 * 1024 * 1024;
const INITIAL_SCREENSHOT_CAPACITY: usize = 1024 * 1024;

#[derive(Default)]
struct ScreenshotAssembler {
    active: Option<ScreenshotStream>,
}

struct ScreenshotStream {
    width: u32,
    height: u32,
    expected_bytes: usize,
    rgb: Vec<u8>,
    failed: bool,
}

impl ScreenshotAssembler {
    fn start(&mut self, width: u32, height: u32) {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(3));
        if let Some(expected_bytes) = expected.filter(|&c| c > 0 && c <= MAX_SCREENSHOT_BYTES) {
            self.active = Some(ScreenshotStream {
                width,
                height,
                expected_bytes,
                rgb: Vec::with_capacity(expected_bytes.min(INITIAL_SCREENSHOT_CAPACITY)),
                failed: false,
            });
        } else {
            self.active = Some(ScreenshotStream {
                width: 0,
                height: 0,
                expected_bytes: 0,
                rgb: Vec::new(),
                failed: true,
            });
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) {
        let Some(stream) = self.active.as_mut() else { return };
        if stream.failed {
            return;
        }
        if stream.rgb.len().saturating_add(chunk.len()) <= stream.expected_bytes {
            stream.rgb.extend_from_slice(chunk);
        } else {
            stream.rgb.clear();
            stream.failed = true;
        }
    }

    fn finish(&mut self) -> Option<Result<(u32, u32, Vec<u8>), ()>> {
        let stream = self.active.take()?;
        if !stream.failed && stream.expected_bytes > 0 && stream.rgb.len() == stream.expected_bytes {
            Some(Ok((stream.width, stream.height, stream.rgb)))
        } else {
            Some(Err(()))
        }
    }

    fn clear(&mut self) {
        self.active = None;
    }
}

#[derive(Clone)]
struct WakeGate {
    alive: Arc<AtomicBool>,
    wake_at: Arc<Mutex<Option<Instant>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeStatus {
    Idle,
    Due,
    Defer(Duration),
}

impl WakeGate {
    fn new() -> Self {
        Self {
            alive: Arc::new(AtomicBool::new(true)),
            wake_at: Arc::new(Mutex::new(None)),
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Record an earliest repaint timestamp if this session is still alive.
    /// Returns `false` once deactivated so stale egui contexts never busy-wake
    /// the main window after game exit.
    fn schedule(&self, at: Instant) -> bool {
        if !self.is_alive() {
            return false;
        }
        let mut slot = self.wake_at.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_alive() {
            *slot = None;
            return false;
        }
        if slot.is_none_or(|s| at < s) {
            *slot = Some(at);
        }
        true
    }

    fn wake_now(&self) -> bool {
        self.schedule(Instant::now())
    }

    fn clear(&self) {
        *self.wake_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn deactivate(&self) {
        self.alive.store(false, Ordering::Release);
        self.clear();
    }

    fn check_due(&self, last_run: Option<Instant>, now: Instant) -> WakeStatus {
        if !self.is_alive() {
            return WakeStatus::Idle;
        }
        let Some(at) = *self.wake_at.lock().unwrap_or_else(|e| e.into_inner()) else {
            return WakeStatus::Idle;
        };
        // At most ~60 frames a second.
        let earliest = last_run.map(|t| t + Duration::from_millis(15)).unwrap_or(now);
        let at = at.max(earliest);
        if at <= now {
            WakeStatus::Due
        } else {
            WakeStatus::Defer(at - now)
        }
    }
}

pub struct Session {
    pub conn: Conn,
    pub ctx: egui::Context,
    size: (u32, u32),
    input: CapturedInput,
    started: Instant,
    /// When the overlay's UI wants to run again (egui's repaint requests).
    wake_gate: WakeGate,
    last_run: Option<Instant>,
    /// The last frame sent drew nothing.
    sent_empty: bool,
    pixels_per_point: f32,
    theme: Option<ui::Theme>,
    fps: Option<u32>,
    shot_buf: ScreenshotAssembler,
    disconnected: bool,
}

impl Session {
    pub fn new(conn: Conn, main: &egui::Context, rt: &tokio::runtime::Runtime, theme: &ui::Theme, fonts: Option<&ui::CustomFonts>) -> Self {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        ui::install_fonts_for_theme(&ctx, false, theme.weight_preset, fonts);
        crate::image_cache::ImageCache::install(&ctx, rt.handle().clone());
        theme.apply(&ctx);
        no_animations(&ctx);
        let wake_gate = WakeGate::new();
        let (wg, main) = (wake_gate.clone(), main.clone());
        // Images loading, animations, the clock: run again when it asks,
        // unless the renderer session has already disconnected or exited.
        ctx.set_request_repaint_callback(move |info| {
            if wg.schedule(Instant::now() + info.delay) {
                wake(&main, info.delay);
            }
        });
        let size = (conn.size.0.max(1), conn.size.1.max(1));
        Self {
            conn,
            ctx,
            size,
            input: CapturedInput::default(),
            started: Instant::now(),
            wake_gate,
            last_run: None,
            sent_empty: false,
            pixels_per_point: 1.0,
            theme: Some(theme.clone()),
            fps: None,
            shot_buf: ScreenshotAssembler::default(),
            disconnected: false,
        }
    }

    fn mark_disconnected(&mut self) {
        self.disconnected = true;
        self.wake_gate.deactivate();
        self.input.set_open(&self.ctx, false);
        self.shot_buf.clear();
        self.fps = None;
        self.sent_empty = true;
    }

    pub fn is_alive(&self) -> bool {
        !self.disconnected && !self.conn.is_closed()
    }

    pub fn is_active_for(&self, active_app: Option<AppId>) -> bool {
        self.is_alive() && active_app == Some(self.conn.app_id)
    }

    pub fn send_config(&self, overlay_mods: u8, overlay_vk: u32, shot_mods: u8, shot_vk: u32) {
        if self.is_alive() {
            self.conn.send(&ToGame::Config { overlay_mods, overlay_vk, shot_mods, shot_vk });
        }
    }

    pub fn take_screenshot(&self) -> bool {
        self.is_alive() && self.conn.send(&ToGame::TakeScreenshot)
    }

    /// Read what the game sent. Returns events and whether the game is still alive.
    pub fn poll(&mut self) -> PollResult {
        let mut res = PollResult { alive: true, opened: None, fps: None, screenshot_saved: None, screenshot_rgb: None };
        if self.disconnected || self.conn.is_closed() {
            self.mark_disconnected();
            res.alive = false;
            return res;
        }
        loop {
            match self.conn.from_game.try_recv() {
                Ok(FromGame::Opened(open)) => {
                    self.input.set_open(&self.ctx, open);
                    res.opened = Some(open);
                    self.wake_now();
                }
                Ok(FromGame::Resize { width, height }) => {
                    if width > 0 && height > 0 {
                        self.size = (width, height);
                        self.wake_now();
                    }
                }
                Ok(FromGame::Input { modifiers, events }) => {
                    if self.input.push(modifiers, events, self.native()) {
                        self.wake_now();
                    }
                }
                Ok(FromGame::Fps(n)) => {
                    if self.fps != Some(n) {
                        self.fps = Some(n);
                        self.wake_now();
                    }
                    res.fps = Some(n);
                }
                Ok(FromGame::Screenshot(ok)) => {
                    res.screenshot_saved = Some(ok);
                    self.wake_now();
                    return res;
                }
                Ok(FromGame::ScreenshotStart { width, height }) => {
                    self.shot_buf.start(width, height);
                }
                Ok(FromGame::ScreenshotChunk(chunk)) => {
                    self.shot_buf.push_chunk(&chunk);
                }
                Ok(FromGame::ScreenshotEnd) => {
                    match self.shot_buf.finish() {
                        Some(Ok((w, h, rgb))) => {
                            res.screenshot_rgb = Some((w, h, rgb));
                            self.wake_now();
                            // Deliver before another screenshot or disconnect can replace this result.
                            return res;
                        }
                        Some(Err(())) => {
                            res.screenshot_saved = Some(false);
                            self.wake_now();
                            return res;
                        }
                        None => {}
                    }
                }
                Ok(FromGame::Hello { .. }) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => return res,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.mark_disconnected();
                    res.alive = false;
                    res.opened = None;
                    return res;
                }
            }
        }
    }

    /// Points per back-buffer pixel: sized as if the game's resolution were
    /// a 1080p screen.
    fn native(&self) -> f32 {
        (self.size.1.max(1) as f32 / 1080.0).clamp(0.75, 3.0)
    }

    /// Keep the overlay's look in step with the app's theme.
    pub fn theme(&mut self, theme: &ui::Theme) {
        if self.theme.as_ref() != Some(theme) {
            theme.apply(&self.ctx);
            no_animations(&self.ctx);
            self.theme = Some(theme.clone());
            self.wake_now();
        }
    }

    pub(crate) fn wake_now(&self) {
        self.wake_gate.wake_now();
    }

    /// Tell the game to open or close (the overlay's close button, Esc, a
    /// game asking for a dialog).
    pub fn set_open(&mut self, open: bool) {
        if !self.is_alive() {
            self.mark_disconnected();
            return;
        }
        if self.input.set_open(&self.ctx, open) {
            if !self.conn.send(&ToGame::SetOpen(open)) {
                self.mark_disconnected();
                return;
            }
            self.wake_now();
        }
    }

    /// Only allow opening when this renderer belongs to `active_app`.
    /// A mismatched or disconnected session always releases game input.
    pub fn set_open_for(&mut self, active_app: Option<AppId>, open: bool) {
        self.set_open(open && self.is_active_for(active_app));
    }
}

// Pinned panels can still draw after the game has taken back input. Process
// capture edges in wire order, even when a single poll ends up open again.
#[derive(Default)]
struct CapturedInput {
    open: bool,
    cancel_pointer: bool,
    events: Vec<Event>,
    modifiers: Modifiers,
}

impl CapturedInput {
    fn set_open(&mut self, ctx: &egui::Context, open: bool) -> bool {
        if self.open == open {
            return false;
        }
        self.open = open;
        if !open {
            self.events.clear();
            self.modifiers = Modifiers::default();
            // This context belongs only to the in-game renderer. Cancel
            // held inputs without inventing a release that could click.
            self.cancel_pointer |= ctx.input_mut(|i| {
                let held = i.pointer.any_down();
                i.keys_down.clear();
                i.modifiers = Modifiers::default();
                i.pointer = Default::default();
                held
            });
            ctx.stop_dragging();
            ctx.memory_mut(|m| m.stop_text_input());
            egui::Popup::close_all(ctx);
        }
        true
    }

    fn take_events(&mut self) -> Vec<Event> {
        // egui clears the previous click target in a pass with no held
        // buttons. If we reopened before that pass, defer the first click.
        if std::mem::take(&mut self.cancel_pointer)
            && self.events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
        {
            return Vec::new();
        }
        std::mem::take(&mut self.events)
    }

    fn push(&mut self, mods: u8, events: Vec<Input>, ppp: f32) -> bool {
        if !self.open {
            return false;
        }
        let m = Modifiers {
            alt: mods & wire::MOD_ALT != 0,
            ctrl: mods & wire::MOD_CTRL != 0,
            shift: mods & wire::MOD_SHIFT != 0,
            mac_cmd: false,
            command: mods & wire::MOD_CTRL != 0,
        };
        if m != self.modifiers {
            self.modifiers = m;
            self.events.push(Event::ModifiersChanged(m));
        }
        let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
        let pos = |x: f32, y: f32| Pos2::new(x / ppp, y / ppp);
        for e in events {
            match e {
                Input::Move { x, y } if x.is_finite() && y.is_finite() => self.events.push(Event::PointerMoved(pos(x, y))),
                Input::Move { .. } => {}
                Input::Button { button, down, x, y } if x.is_finite() && y.is_finite() => {
                    let button = match button {
                        0 => PointerButton::Primary,
                        1 => PointerButton::Secondary,
                        2 => PointerButton::Middle,
                        3 => PointerButton::Extra1,
                        _ => PointerButton::Extra2,
                    };
                    self.events.push(Event::PointerMoved(pos(x, y)));
                    self.events.push(Event::PointerButton { pos: pos(x, y), button, pressed: down, modifiers: m });
                }
                Input::Button { .. } => {}
                Input::Wheel { x, y } if x.is_finite() && y.is_finite() => self.events.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: Vec2::new(x, y),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: m,
                }),
                Input::Wheel { .. } => {}
                Input::Key { vk, down, repeat } => {
                    if down && m.ctrl {
                        match vk {
                            0x43 => self.events.push(Event::Copy),
                            0x58 => self.events.push(Event::Cut),
                            // Ctrl+V comes as Paste with the text.
                            0x56 => continue,
                            _ => {}
                        }
                    }
                    if let Some(key) = key_from_vk(vk) {
                        // egui recomputes repeat from its held keys. A hold
                        // across capture loss must not become a submit, click or Back.
                        // Text and arrow repeats stay available to editors.
                        if down && repeat && matches!(key, Key::Escape | Key::BrowserBack | Key::Enter | Key::Space) {
                            continue;
                        }
                        self.events.push(Event::Key { key, physical_key: None, pressed: down, repeat, modifiers: m });
                    }
                }
                Input::Text(t) => self.events.push(Event::Text(t)),
                Input::Paste(t) => self.events.push(Event::Paste(t)),
                Input::Leave => self.events.push(Event::PointerGone),
            }
        }
        true
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.wake_gate.deactivate();
        self.shot_buf.clear();
    }
}

impl Session {
    /// Whether the UI should run now; if not yet, asks the main window to
    /// come back in time.
    fn due(&self, main: &egui::Context) -> bool {
        match self.wake_gate.check_due(self.last_run, Instant::now()) {
            WakeStatus::Idle => false,
            WakeStatus::Due => true,
            WakeStatus::Defer(delay) => {
                wake(main, delay);
                false
            }
        }
    }

    /// Run the overlay UI with the game's input and send the frame. `draw`
    /// is false when nothing should show (closed, nothing pinned).
    pub fn run(&mut self, main: &egui::Context, draw: bool, ui: impl FnMut(&mut egui::Ui)) {
        if !self.is_alive() {
            self.mark_disconnected();
            return;
        }
        if !draw {
            if !self.sent_empty {
                if !self.conn.send(&ToGame::Frame { pixels_per_point: self.pixels_per_point, cursor: wire::cursor::ARROW, set: vec![], free: vec![], meshes: vec![] }) {
                    self.mark_disconnected();
                    return;
                }
                self.sent_empty = true;
            }
            self.wake_gate.clear();
            self.input.events.clear();
            return;
        }
        if self.sent_empty {
            self.sent_empty = false;
            self.wake_now();
        }
        if !self.due(main) {
            return;
        }
        self.wake_gate.clear();
        self.last_run = Some(Instant::now());
        let (w, h) = (self.size.0.max(1) as f32, self.size.1.max(1) as f32);
        // Sized for the game's resolution, like it was a 1080p screen.
        let native = self.native();
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h) / native)),
            time: Some(self.started.elapsed().as_secs_f64()),
            predicted_dt: 1.0 / 60.0,
            events: self.input.take_events(),
            focused: true,
            max_texture_side: Some(8192),
            ..Default::default()
        };
        let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        vp.native_pixels_per_point = Some(native);
        vp.focused = Some(true);
        vp.monitor_size = Some(Vec2::new(w, h) / native);
        if !self.input.events.is_empty() {
            // Only the single deferred batch above. Never wake a hidden overlay.
            self.wake_now();
            wake(main, Duration::from_millis(15));
        }
        let mut out = self.ctx.run_ui(raw, ui);
        self.pixels_per_point = out.pixels_per_point;
        for c in &out.platform_output.commands {
            match c {
                egui::OutputCommand::CopyText(t) => main.copy_text(t.clone()),
                egui::OutputCommand::OpenUrl(u) => {
                    if crate::links::validate_http_url(&u.url).is_some() {
                        main.open_url(u.clone());
                    }
                }
                _ => {}
            }
        }
        if let Some(info) = out.viewport_output.get(&egui::ViewportId::ROOT) {
            if info.repaint_delay < Duration::from_secs(3600) {
                let at = Instant::now() + info.repaint_delay;
                if self.wake_gate.schedule(at) {
                    wake(main, info.repaint_delay.max(Duration::from_millis(15)));
                }
            }
        }
        let cursor = cursor(out.platform_output.cursor_icon);
        let mut textures = std::mem::take(&mut out.textures_delta);
        let set = textures
            .set
            .iter()
            .flat_map(|(id, deltas)| deltas.iter().map(move |d| (id, d)))
            .map(|(id, d)| {
                let egui::ImageData::Color(img) = &d.image;
                wire::TexSet {
                    id: tex_id(*id),
                    pos: d.pos.map(|[x, y]| [x as u32, y as u32]),
                    size: [img.size[0] as u32, img.size[1] as u32],
                    linear: d.options.magnification == egui::TextureFilter::Linear,
                    rgba: img.as_raw().to_vec(),
                }
            })
            .collect();
        let free = textures.free.iter().map(|id| tex_id(*id)).collect();
        // Handed to the game; egui checks that nobody dropped them unseen.
        textures.clear();
        let meshes = self
            .ctx
            .tessellate(out.shapes, out.pixels_per_point)
            .into_iter()
            .filter_map(|p| match p.primitive {
                egui::epaint::Primitive::Mesh(m) if !m.indices.is_empty() => {
                    let mut vertices = Vec::with_capacity(m.vertices.len() * wire::VERTEX_SIZE);
                    for v in &m.vertices {
                        for f in [v.pos.x, v.pos.y, v.uv.x, v.uv.y] {
                            vertices.extend_from_slice(&f.to_le_bytes());
                        }
                        vertices.extend_from_slice(&v.color.to_array());
                    }
                    let c = p.clip_rect;
                    Some(wire::Mesh { clip: [c.min.x, c.min.y, c.max.x, c.max.y], texture: tex_id(m.texture_id), vertices, indices: m.indices })
                }
                _ => None,
            })
            .collect();
        if !self.conn.send(&ToGame::Frame { pixels_per_point: out.pixels_per_point, cursor, set, free, meshes }) {
            self.mark_disconnected();
        }
    }
}

fn tex_id(id: egui::TextureId) -> u64 {
    match id {
        egui::TextureId::Managed(n) => n << 1,
        egui::TextureId::User(n) => (n << 1) | 1,
    }
}

fn cursor(c: egui::CursorIcon) -> u8 {
    use egui::CursorIcon as C;
    use wire::cursor::*;
    match c {
        C::PointingHand => HAND,
        C::Text | C::VerticalText => TEXT,
        C::ResizeHorizontal | C::ResizeEast | C::ResizeWest | C::ResizeColumn => RESIZE_H,
        C::ResizeVertical | C::ResizeNorth | C::ResizeSouth | C::ResizeRow => RESIZE_V,
        C::ResizeNwSe | C::ResizeNorthWest | C::ResizeSouthEast => RESIZE_NWSE,
        C::ResizeNeSw | C::ResizeNorthEast | C::ResizeSouthWest => RESIZE_NESW,
        C::Move | C::Grab | C::Grabbing | C::AllScroll => MOVE,
        C::NotAllowed | C::NoDrop => NOT_ALLOWED,
        _ => ARROW,
    }
}

/// Windows virtual-key code to egui's key.
fn key_from_vk(vk: u32) -> Option<Key> {
    Some(match vk {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::ArrowLeft,
        0x26 => Key::ArrowUp,
        0x27 => Key::ArrowRight,
        0x28 => Key::ArrowDown,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x30..=0x39 => Key::from_name(&char::from_u32(vk)?.to_string())?,
        0x41..=0x5A => Key::from_name(&char::from_u32(vk)?.to_string())?,
        0x70..=0x7B => Key::from_name(&format!("F{}", vk - 0x6F))?,
        // Only an already delivered VK_BROWSER_BACK. Printable B is text,
        // and the renderer has no ownership signal for a physical gamepad.
        0xA6 => Key::BrowserBack,
        0xBA => Key::Semicolon,
        0xBB => Key::Equals,
        0xBC => Key::Comma,
        0xBD => Key::Minus,
        0xBE => Key::Period,
        0xBF => Key::Slash,
        0xC0 => Key::Backtick,
        0xDB => Key::OpenBracket,
        0xDC => Key::Backslash,
        0xDD => Key::CloseBracket,
        0xDE => Key::Quote,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_reopen_uses_only_the_new_input_batch() {
        let ctx = egui::Context::default();
        let mut input = CapturedInput::default();
        let enter = Input::Key { vk: 0x0D, down: true, repeat: false };
        assert!(!input.push(0, vec![enter.clone()], 1.0));
        assert!(input.set_open(&ctx, true));
        assert!(input.push(wire::MOD_CTRL, vec![Input::Paste("old".into()), enter.clone()], 1.0));
        assert!(input.set_open(&ctx, false));
        assert!(!input.push(0, vec![enter], 1.0));
        assert!(input.set_open(&ctx, true));
        assert!(input.push(0, vec![Input::Text("new".into())], 1.0));
        assert!(!input.set_open(&ctx, true));
        assert!(matches!(input.events.as_slice(), [Event::Text(t)] if t == "new"));
        assert!(input.modifiers.is_none());
    }

    #[test]
    fn renderer_close_cancels_drag_without_clicking_on_reopen() {
        let ctx = egui::Context::default();
        let mut input = CapturedInput::default();
        let press = Input::Button { button: 0, down: true, x: 9.0, y: 8.0 };
        input.set_open(&ctx, true);
        input.push(wire::MOD_CTRL, vec![press.clone(), Input::Key { vk: 0x1B, down: true, repeat: false }], 1.0);
        let raw = egui::RawInput { events: input.take_events(), ..Default::default() };
        let _ = ctx.run_ui(raw, |_| {});
        assert!(ctx.input(|i| i.pointer.any_down() && i.key_down(Key::Escape)));
        input.set_open(&ctx, false);
        assert!(ctx.input(|i| !i.pointer.any_down() && i.keys_down.is_empty() && i.modifiers.is_none()));
        input.set_open(&ctx, true);
        input.push(0, vec![press], 1.0);
        assert!(input.take_events().is_empty());
        let _ = ctx.run_ui(Default::default(), |ui| assert!(!ui.input(|i| i.pointer.any_click())));
        assert!(matches!(input.take_events().as_slice(),
            [Event::PointerMoved(_), Event::PointerButton { pressed: true, .. }]));
        assert!(input.take_events().is_empty());
    }

    #[test]
    fn renderer_back_only_accepts_an_explicit_fresh_navigation_key() {
        let ctx = egui::Context::default();
        let mut input = CapturedInput::default();
        input.set_open(&ctx, true);
        let key = |vk, down, repeat| Input::Key { vk, down, repeat };
        input.push(0, vec![
            key(0x42, true, false), Input::Text("b".into()),
            key(0xC4, true, false), // VK_GAMEPAD_B has no exclusive owner on this wire.
            key(0x1B, true, true), key(0xA6, true, true),
            key(0x0D, true, true), key(0x20, true, true),
            key(0xA6, true, false), key(0xA6, false, false),
        ], 1.0);
        assert!(matches!(input.take_events().as_slice(), [
            Event::Key { key: Key::B, pressed: true, .. }, Event::Text(t),
            Event::Key { key: Key::BrowserBack, pressed: true, .. },
            Event::Key { key: Key::BrowserBack, pressed: false, .. },
        ] if t == "b"));
    }

    #[test]
    fn keys() {
        assert_eq!(key_from_vk(0x41), Some(Key::A));
        assert_eq!(key_from_vk(0x35), Some(Key::Num5));
        assert_eq!(key_from_vk(0x7B), Some(Key::F12));
        assert_eq!(key_from_vk(0x1B), Some(Key::Escape));
        assert_eq!(key_from_vk(0xFF), None);
    }

    #[test]
    fn non_finite_pointer_and_scale_values_never_poison_input() {
        let ctx = egui::Context::default();
        let mut input = CapturedInput::default();
        input.set_open(&ctx, true);
        assert!(input.push(
            0,
            vec![
                Input::Move { x: f32::NAN, y: 10.0 },
                Input::Button { button: 0, down: true, x: f32::INFINITY, y: 2.0 },
                Input::Wheel { x: 0.0, y: f32::NEG_INFINITY },
                Input::Move { x: 24.0, y: 12.0 },
            ],
            0.0,
        ));
        assert!(matches!(
            input.take_events().as_slice(),
            [Event::PointerMoved(p)] if *p == Pos2::new(24.0, 12.0)
        ));
    }

    #[test]
    fn screenshot_assembler_rejects_truncated_oversized_and_invalid_streams() {
        let mut asm = ScreenshotAssembler::default();
        // Stray end without start produces no spurious failure.
        assert!(asm.finish().is_none());

        // Valid exact-size stream succeeds.
        asm.start(2, 2);
        asm.push_chunk(&[1, 2, 3, 4, 5, 6]);
        asm.push_chunk(&[7, 8, 9, 10, 11, 12]);
        assert_eq!(asm.finish(), Some(Ok((2, 2, (1..=12).collect()))));

        // Truncated stream reports a clean error on end.
        asm.start(2, 2);
        asm.push_chunk(&[1, 2, 3]);
        assert_eq!(asm.finish(), Some(Err(())));

        // Oversized chunk beyond declared dimensions fails cleanly.
        asm.start(1, 1);
        asm.push_chunk(&[1, 2, 3, 4]);
        assert_eq!(asm.finish(), Some(Err(())));

        // Zero or overflowing dimensions fail cleanly on end.
        asm.start(0, 10);
        asm.push_chunk(&[1, 2, 3]);
        assert_eq!(asm.finish(), Some(Err(())));

        asm.start(u32::MAX, u32::MAX);
        assert_eq!(asm.finish(), Some(Err(())));

        // Disconnect clear drops any half-received capture.
        asm.start(2, 2);
        asm.push_chunk(&[1, 2, 3]);
        asm.clear();
        assert!(asm.finish().is_none());
    }

    #[test]
    fn wake_gate_suppresses_repaints_after_disconnect_without_busy_waking() {
        let gate = WakeGate::new();
        let cb_handle = gate.clone();
        let now = Instant::now();

        assert!(gate.is_alive());
        assert_eq!(gate.check_due(None, now), WakeStatus::Idle);

        // Active session accepts repaint schedules and throttles to ~60Hz.
        assert!(cb_handle.schedule(now));
        assert_eq!(gate.check_due(None, now), WakeStatus::Due);
        assert!(matches!(gate.check_due(Some(now), now), WakeStatus::Defer(d) if d == Duration::from_millis(15)));

        // Deactivating on disconnect/exit clears pending wakes and rejects
        // any late repaint callbacks from background image loaders.
        gate.deactivate();
        assert!(!gate.is_alive());
        assert_eq!(gate.check_due(None, now + Duration::from_secs(1)), WakeStatus::Idle);
        assert!(!cb_handle.schedule(now));
        assert!(!gate.wake_now());
        assert_eq!(gate.check_due(None, now + Duration::from_secs(1)), WakeStatus::Idle);
    }
}

/// The in-game UI only gets frames when the app's main window repaints, so
/// fades and smooth scrolling stutter there. Hover and scroll change at once.
fn no_animations(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.animation_time = 0.0;
        s.scroll_animation = egui::style::ScrollAnimation::none();
    });
}

/// The helper window whose frames run the in-game overlay (see
/// `overlay::keep_ticking`).
pub fn tick() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("steaminrust-ingame-tick")
}

/// Ask for an in-game overlay frame after `delay`: on the helper window, and
/// on the main window (which runs it when the helper can't).
pub fn wake(main: &egui::Context, delay: Duration) {
    main.request_repaint_after_for(delay, tick());
    main.request_repaint_after_for(delay, egui::ViewportId::ROOT);
}
