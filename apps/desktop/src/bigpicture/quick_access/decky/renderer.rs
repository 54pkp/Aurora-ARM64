//! Duplex transport for the packaged, isolated GTK renderer. The only protocol
//! is JSON lines plus a length-delimited PNG immediately after a frame header.
//! There is no polling, WebKit address, plugin filename or token in argv.
use serde_json::{Value, json};
use tokio::sync::mpsc::{Receiver, Sender};

/// Build a `"bridge"` envelope forwarding a loopback HTTP stream chunk to JS
/// (Contract A1/A3 — reuses existing whitelisted `"bridge"` action, zero `bridge.py` changes).
pub(super) fn http_stream_chunk_command(stream_id: u64, data: String) -> Value {
    json!({
        "action": "bridge",
        "data": {
            "kind": "http_chunk",
            "id": stream_id,
            "data": data,
        }
    })
}

/// Build a `"bridge"` envelope closing a loopback HTTP stream on JS
/// (Contract A1/A3 — reuses existing whitelisted `"bridge"` action, zero `bridge.py` changes).
pub(super) fn http_stream_close_command(stream_id: u64, error: Option<String>) -> Value {
    let mut payload = serde_json::Map::new();
    payload.insert("kind".to_owned(), Value::String("http_close".to_owned()));
    payload.insert("id".to_owned(), json!(stream_id));
    if let Some(code) = error {
        payload.insert("error".to_owned(), Value::String(code));
    }
    json!({
        "action": "bridge",
        "data": Value::Object(payload),
    })
}

/// Build an `"update"` envelope pushing live `themeCss` and/or `lockScreenActive`
/// changes to JS (Contracts A4 & A6 — reuses existing whitelisted `"update"` action).
pub(super) fn live_state_update_command(theme_css: Option<String>, lock_screen_active: Option<bool>) -> Option<Value> {
    let mut data = serde_json::Map::new();
    if let Some(css) = theme_css {
        data.insert("themeCss".to_owned(), Value::String(css));
    }
    if let Some(locked) = lock_screen_active {
        data.insert("lockScreenActive".to_owned(), Value::Bool(locked));
    }
    if data.is_empty() {
        return None;
    }
    Some(json!({
        "action": "update",
        "data": Value::Object(data),
    }))
}

pub(super) struct PaintFrame {
    pub(super) image: egui::ColorImage,
    pub(super) visibility_epoch: u64,
}

impl PaintFrame {
    pub(super) fn new(image: egui::ColorImage, visibility_epoch: u64) -> Self {
        Self { image, visibility_epoch }
    }
}

pub(super) enum Event {
    Frame(PaintFrame),
    Message(Value),
}

// No OS error strings, paths, command payloads, JS, or renderer logs.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Error {
    #[cfg(not(target_os = "linux"))]
    Unsupported,
    Unavailable,
    Command,
    Protocol,
    Frame,
    Timeout,
    Exited,
    Bridge(u8),
    Cancelled,
}

#[allow(dead_code)]
impl Error {
    /// Whether retrying the isolated plugin renderer is actionable for this failure.
    pub(super) const fn is_retryable(self) -> bool {
        match self {
            #[cfg(not(target_os = "linux"))]
            Self::Unsupported => false,
            Self::Cancelled => false,
            Self::Unavailable
            | Self::Command
            | Self::Protocol
            | Self::Frame
            | Self::Timeout
            | Self::Exited
            | Self::Bridge(_) => true,
        }
    }
}

/// Visual fallback state, handheld 1080p@150% layout bounds, focus ergonomics,
/// and smooth scroll clamping for the isolated Decky plugin viewport.
#[allow(dead_code)]
pub(super) mod presentation {
    use super::Error;
    use egui::{Color32, ColorImage, CornerRadius, Painter, Pos2, Rect, pos2, vec2};

    /// Steam Game Mode QAM surface tokens (`sp.css`): `#23262e` elevated surface,
    /// `#0e141b` recessed canvas, `#1a9fff` active accent.
    pub(in super::super) const STEAM_SURFACE_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    pub(in super::super) const STEAM_CANVAS_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
    pub(super) const STEAM_BORDER: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
    pub(super) const STEAM_FOCUS_BORDER: Color32 = Color32::WHITE;
    pub(super) const STEAM_ACCENT: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);

    /// Paint the isolated Decky plugin viewport backdrop when
    /// `ActiveSkin::SteamGameMode` is active (borderless full-width canvas,
    /// zero white hard border or Aurora rounded pill bleed).
    pub(in super::super) fn paint_panel_surface(painter: &Painter, rect: Rect, steam_skin: bool, _focused: bool) {
        if !steam_skin {
            return;
        }
        painter.rect_filled(rect, CornerRadius::ZERO, STEAM_CANVAS_BG);
    }

    pub(super) const MIN_BRIDGE_WIDTH: usize = 260;
    pub(super) const MAX_BRIDGE_WIDTH: usize = 1920;
    pub(super) const MIN_BRIDGE_HEIGHT: usize = 200;
    pub(super) const MAX_BRIDGE_HEIGHT: usize = 1200;

    pub(super) const QAM_MIN_WIDTH: f32 = 325.0;
    pub(super) const QAM_MAX_WIDTH: f32 = 768.0;
    pub(super) const QAM_MIN_HEIGHT: f32 = 200.0;
    pub(super) const QAM_MAX_HEIGHT: f32 = 1120.0;

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(super) struct FocusMetrics {
        pub(super) padding: f32,
        pub(super) bottom_margin: f32,
        pub(super) min_target_height: f32,
        pub(super) focus_ring_width: f32,
        pub(super) focus_ring_outset: f32,
        pub(super) scroll_focus_margin: f32,
    }

    impl FocusMetrics {
        pub(super) fn for_scale(scale: f32) -> Self {
            let s = if scale.is_finite() { scale.clamp(0.5, 3.0) } else { 1.0 };
            Self {
                padding: 12.0 * s,
                bottom_margin: 16.0 * s,
                min_target_height: 44.0 * s,
                focus_ring_width: (2.5 * s).clamp(2.0, 4.0),
                focus_ring_outset: (2.0 * s).clamp(2.0, 4.0),
                scroll_focus_margin: (24.0 * s).clamp(16.0, 48.0),
            }
        }

        pub(super) fn focus_inset(self) -> f32 {
            self.focus_ring_outset + self.focus_ring_width
        }
    }

    pub(super) fn clamp_bridge_size(width: f32, height: f32) -> [usize; 2] {
        let w = if width.is_finite() {
            width.clamp(MIN_BRIDGE_WIDTH as f32, MAX_BRIDGE_WIDTH as f32).round() as usize
        } else {
            MIN_BRIDGE_WIDTH
        };
        let h = if height.is_finite() {
            height.clamp(MIN_BRIDGE_HEIGHT as f32, MAX_BRIDGE_HEIGHT as f32).round() as usize
        } else {
            MIN_BRIDGE_HEIGHT
        };
        [w, h]
    }

    pub(super) fn qam_surface_size(available_width: f32, available_height: f32) -> [usize; 2] {
        let w = if available_width.is_finite() {
            available_width.clamp(QAM_MIN_WIDTH, QAM_MAX_WIDTH).round() as usize
        } else {
            QAM_MIN_WIDTH as usize
        };
        let h = if available_height.is_finite() {
            available_height.clamp(QAM_MIN_HEIGHT, QAM_MAX_HEIGHT).round() as usize
        } else {
            QAM_MIN_HEIGHT as usize
        };
        [w, h]
    }

    /// Invert the full-UV WebKit texture quad after testing visibility against
    /// the drawer clip. Clipping does not change the source CSS viewport.
    #[derive(Clone, Copy)]
    pub(in super::super) struct TextureHitMap {
        rect: Rect,
        visible: Rect,
        cover: Option<Rect>,
        size: [u32; 2],
    }

    impl TextureHitMap {
        pub(in super::super) fn new(rect: Rect, clip: Rect, size: [u32; 2]) -> Option<Self> {
            if !rect.is_finite() || !rect.is_positive() || !clip.is_positive() || size.contains(&0) {
                return None;
            }
            let visible = rect.intersect(clip);
            visible.is_positive().then_some(Self { rect, visible, cover: None, size })
        }

        /// Exclude the exact clipped native overlay without rescaling the CSS page.
        pub(in super::super) fn excluding(mut self, cover: Option<Rect>) -> Self {
            self.cover = cover
                .filter(|r| r.is_finite())
                .map(|r| r.intersect(self.visible))
                .filter(|r| r.is_positive());
            self
        }

        pub(in super::super) fn contains(self, pos: Pos2) -> bool {
            let in_rect = |rect: Rect| {
                rect.left() <= pos.x && pos.x < rect.right()
                    && rect.top() <= pos.y && pos.y < rect.bottom()
            };
            in_rect(self.visible) && !self.cover.is_some_and(in_rect)
        }

        // Wheel motion is in egui points, not CSS pixels. The fitted
        // texture scale can differ from the drawer's nominal UI scale.
        pub(in super::super) fn page_delta_y(self, points: f32) -> f32 {
            (f64::from(points) * f64::from(self.size[1])
                / (f64::from(self.rect.bottom()) - f64::from(self.rect.top()))) as f32
        }

        pub(in super::super) fn page_pixel(self, pos: Pos2) -> Option<[i32; 2]> {
            if !self.contains(pos) {
                return None;
            }
            // The image covers [0, width) × [0, height) in CSS coordinates.
            // Rounding to the closest of width-1 pixel centers shifts a tap
            // across DOM boundaries on the right/bottom half of the texture.
            let axis = |p: f32, min: f32, max: f32, size: u32| {
                let n = (f64::from(p) - f64::from(min)) * f64::from(size);
                ((n / (f64::from(max) - f64::from(min))) as i32)
                    .clamp(0, size.saturating_sub(1) as i32)
            };
            Some([
                axis(pos.x, self.rect.left(), self.rect.right(), self.size[0]),
                axis(pos.y, self.rect.top(), self.rect.bottom(), self.size[1]),
            ])
        }
    }

    #[derive(Clone, Copy)]
    pub(in super::super) enum DrawerEdges { FocusInset, Flush }

    /// Fit the complete CSS viewport at a single scale. The Steam body is
    /// flush under its sticky header; the native rows reserve a focus inset.
    pub(in super::super) fn fit_in_drawer(
        clip: Rect, start_y: f32, surface: [usize; 2], scale: f32, edges: DrawerEdges,
    ) -> Rect {
        if !clip.is_finite() || !clip.is_positive() || !start_y.is_finite() || surface.contains(&0) {
            let origin = if clip.min.is_finite() { clip.min } else { Pos2::ZERO };
            return Rect::from_min_size(origin, egui::Vec2::ZERO);
        }
        let (inset, bottom_margin) = match edges {
            DrawerEdges::Flush => (0.0, 0.0),
            DrawerEdges::FocusInset => {
                let m = FocusMetrics::for_scale(scale);
                (m.focus_inset(), m.bottom_margin)
            }
        };
        let avail_w = (clip.width() - inset * 2.0).max(0.0);
        let floor = (clip.bottom() - bottom_margin - inset).max(clip.top());
        let top = start_y.max(clip.top() + inset).min(floor);
        let avail_h = (floor - top).max(0.0);
        let sw = surface[0].max(1) as f32;
        let sh = surface[1].max(1) as f32;
        let fit = (avail_w / sw).min(avail_h / sh).max(0.0);
        let fitted = vec2(sw * fit, sh * fit);
        let center_x = clip.center().x;
        let left = center_x - fitted.x * 0.5;
        // Reconstructing the fitted quad from a rounded size can put an edge
        // one f32 step outside its bounds. Constrain the painted quad itself;
        // the same quad is also inverted by touch, with a half-open clip.
        Rect::from_min_size(pos2(left, top), fitted).intersect(Rect::from_min_max(
            pos2((clip.left() + inset).min(center_x), top),
            pos2((clip.right() - inset).max(center_x), floor),
        ))
    }

    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    pub(super) enum RenderPhase {
        Loading { mounted: bool, step: u8 },
        Ready,
        Failed { error: Error, retryable: bool },
    }

    /// Immediate visual loading/error fallback surface cache. Reuses the
    /// underlying pixel buffer across loading steps and releases it once the
    /// first live plugin frame paints.
    pub(in super::super) struct ViewPresentation {
        phase: RenderPhase,
        fallback: Option<ColorImage>,
        fallback_key: Option<(RenderPhase, [usize; 2], bool)>,
    }

    impl ViewPresentation {
        pub(in super::super) const fn new() -> Self {
            Self {
                phase: RenderPhase::Loading { mounted: false, step: 0 },
                fallback: None,
                fallback_key: None,
            }
        }

        pub(super) const fn phase(&self) -> RenderPhase {
            self.phase
        }

        pub(super) fn on_mounted(&mut self) {
            if let RenderPhase::Loading { mounted, .. } = &mut self.phase {
                *mounted = true;
            }
        }

        pub(super) fn on_frame(&mut self) {
            self.phase = RenderPhase::Ready;
            self.fallback = None;
            self.fallback_key = None;
        }

        pub(super) fn on_error(&mut self, error: Error) {
            self.phase = RenderPhase::Failed { error, retryable: error.is_retryable() };
        }

        pub(super) fn on_retry(&mut self) {
            self.phase = RenderPhase::Loading { mounted: false, step: 0 };
        }

        pub(in super::super) fn advance_loading(&mut self) {
            if let RenderPhase::Loading { step, .. } = &mut self.phase {
                *step = step.wrapping_add(1) % 8;
            }
        }

        /// Returns a cached fallback image while loading or failed, or `None`
        /// once the live plugin surface is ready.
        pub(super) fn fallback_image(&mut self, size: [usize; 2]) -> Option<&ColorImage> {
            self.fallback_image_for_skin(size, false)
        }

        /// Skin-aware fallback surface (`#23262e` / `#0e141b` borderless canvas
        /// when `steam_skin` is active).
        pub(in super::super) fn fallback_image_for_skin(&mut self, size: [usize; 2], steam_skin: bool) -> Option<&ColorImage> {
            if self.phase == RenderPhase::Ready {
                return None;
            }
            let clamped = [
                size[0].clamp(MIN_BRIDGE_WIDTH, MAX_BRIDGE_WIDTH),
                size[1].clamp(MIN_BRIDGE_HEIGHT, MAX_BRIDGE_HEIGHT),
            ];
            let key = (self.phase, clamped, steam_skin);
            if self.fallback_key == Some(key) {
                return self.fallback.as_ref();
            }
            let bg = if steam_skin { STEAM_CANVAS_BG } else { Color32::from_rgb(20, 24, 33) };
            let border = if steam_skin { STEAM_CANVAS_BG } else { Color32::from_rgb(46, 54, 70) };
            let image = match &mut self.fallback {
                Some(existing) if existing.size == clamped => {
                    existing.pixels.fill(bg);
                    existing
                }
                slot => slot.insert(ColorImage::filled(clamped, bg)),
            };
            let [w, h] = clamped;
            // Subtle 2 px card frame so the loading/error surface never reads as a blank hole.
            for y in 0..h {
                for x in 0..w {
                    if x < 2 || x + 2 >= w || y < 2 || y + 2 >= h {
                        image.pixels[y * w + x] = border;
                    }
                }
            }
            match self.phase {
                RenderPhase::Loading { mounted, step } => {
                    let track = if steam_skin { STEAM_SURFACE_BG } else { Color32::from_rgb(38, 46, 62) };
                    let accent = if steam_skin {
                        STEAM_ACCENT
                    } else if mounted {
                        Color32::from_rgb(108, 174, 255)
                    } else {
                        Color32::from_rgb(82, 134, 214)
                    };
                    let bar_y0 = (h / 2).saturating_sub(3);
                    let bar_y1 = (bar_y0 + 6).min(h.saturating_sub(4));
                    let bar_x0 = w / 6;
                    let bar_x1 = w.saturating_sub(bar_x0);
                    let bar_w = bar_x1.saturating_sub(bar_x0).max(1);
                    let seg_w = (bar_w / 3).max(8);
                    let travel = bar_w.saturating_sub(seg_w);
                    let seg_x0 = bar_x0 + (travel * usize::from(step)) / 7;
                    let seg_x1 = (seg_x0 + seg_w).min(bar_x1);
                    for y in bar_y0..bar_y1 {
                        for x in bar_x0..bar_x1 {
                            image.pixels[y * w + x] = if x >= seg_x0 && x < seg_x1 { accent } else { track };
                        }
                    }
                }
                RenderPhase::Failed { retryable, .. } => {
                    let accent = if retryable {
                        Color32::from_rgb(229, 107, 111)
                    } else {
                        Color32::from_rgb(140, 150, 166)
                    };
                    let bar_h = 6.min(h.saturating_sub(4));
                    for y in 2..(2 + bar_h) {
                        for x in 2..w.saturating_sub(2) {
                            image.pixels[y * w + x] = accent;
                        }
                    }
                    if retryable {
                        let pill_y0 = (h / 2).saturating_sub(14);
                        let pill_y1 = (pill_y0 + 28).min(h.saturating_sub(6));
                        let pill_x0 = w / 4;
                        let pill_x1 = w.saturating_sub(pill_x0);
                        let pill = Color32::from_rgb(56, 70, 96);
                        for y in pill_y0..pill_y1 {
                            for x in pill_x0..pill_x1 {
                                image.pixels[y * w + x] = pill;
                            }
                        }
                    }
                }
                RenderPhase::Ready => {}
            }
            self.fallback_key = Some(key);
            self.fallback.as_ref()
        }
    }

    /// Clamped, smooth scroll-into-view state for gamepad navigation inside the QAM drawer.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(super) struct ScrollViewport {
        offset_y: f32,
        target_y: f32,
        content_height: f32,
        viewport_height: f32,
        focus_margin: f32,
    }

    impl ScrollViewport {
        pub(super) fn new(viewport_height: f32, content_height: f32, scale: f32) -> Self {
            let mut this = Self {
                offset_y: 0.0,
                target_y: 0.0,
                content_height: 0.0,
                viewport_height: 0.0,
                focus_margin: FocusMetrics::for_scale(scale).scroll_focus_margin,
            };
            this.set_bounds(viewport_height, content_height);
            this
        }

        pub(super) fn set_bounds(&mut self, viewport_height: f32, content_height: f32) {
            self.viewport_height = if viewport_height.is_finite() { viewport_height.max(0.0) } else { 0.0 };
            self.content_height = if content_height.is_finite() { content_height.max(0.0) } else { 0.0 };
            let max = self.max_offset();
            self.offset_y = self.offset_y.clamp(0.0, max);
            self.target_y = self.target_y.clamp(0.0, max);
        }

        pub(super) fn max_offset(&self) -> f32 {
            (self.content_height - self.viewport_height).max(0.0)
        }

        pub(super) const fn offset(&self) -> f32 {
            self.offset_y
        }

        pub(super) const fn target(&self) -> f32 {
            self.target_y
        }

        pub(super) fn scroll_by(&mut self, delta: f32) {
            if !delta.is_finite() {
                return;
            }
            self.target_y = (self.target_y + delta).clamp(0.0, self.max_offset());
        }

        /// Adjusts `target_y` so `[item_top, item_bottom]` plus focus margin is
        /// comfortably visible without clipping inside the viewport.
        pub(super) fn ensure_visible(&mut self, item_top: f32, item_bottom: f32) {
            if !item_top.is_finite() || !item_bottom.is_finite() {
                return;
            }
            let top = item_top.min(item_bottom);
            let bottom = item_top.max(item_bottom);
            let padded_top = (top - self.focus_margin).max(0.0);
            let padded_bottom = bottom + self.focus_margin;
            let max = self.max_offset();
            if padded_bottom - padded_top >= self.viewport_height {
                self.target_y = padded_top.clamp(0.0, max);
            } else if padded_top < self.target_y {
                self.target_y = padded_top.clamp(0.0, max);
            } else if padded_bottom > self.target_y + self.viewport_height {
                self.target_y = (padded_bottom - self.viewport_height).clamp(0.0, max);
            }
        }

        /// Advances smooth scrolling toward `target_y`. Returns `true` while
        /// still animating and `false` once settled.
        pub(super) fn step(&mut self, dt_secs: f32) -> bool {
            let max = self.max_offset();
            self.target_y = self.target_y.clamp(0.0, max);
            if !dt_secs.is_finite() || dt_secs <= 0.0 {
                return (self.target_y - self.offset_y).abs() > 0.5;
            }
            let alpha = 1.0 - (-18.0 * dt_secs.min(0.1)).exp();
            self.offset_y = (self.offset_y + (self.target_y - self.offset_y) * alpha).clamp(0.0, max);
            if (self.target_y - self.offset_y).abs() <= 0.5 {
                self.offset_y = self.target_y;
                false
            } else {
                true
            }
        }
    }
}

// Fixed for every installed client. The stand-alone synthetic controller
// supplies its own renderer module when running under CPU emulation.
pub(super) const fn mount_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(12)
}

pub(super) async fn run(boot: Value, input: Receiver<Value>, output: Sender<Event>) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    {
        let exe = std::env::current_exe().map_err(|_| Error::Unavailable)?;
        let helper = exe.parent().ok_or(Error::Unavailable)?.join("libexec/decky/start-host");
        linux::launch(helper, boot, input, output).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (boot, input, output);
        Err(Error::Unsupported)
    }
}

#[cfg(any(target_os = "linux", test))]
mod codec {
    use super::{Error, Value};
    use image::{ColorType, ImageDecoder, codecs::png::PngDecoder};
    use std::io::{self, Cursor};

    // bridge.py checks the whole receive buffer before splitting it. Leave
    // room for the rest of the final os.read, which can include the next line.
    const MAX_LINE: usize = 8 * 1024 * 1024 - 65536;
    pub(super) const MAX_PNG: usize = 6 * 1024 * 1024;
    // A Unicode scalar posted by the page can become two \uXXXX escapes
    // through json.dumps(ensure_ascii=True) on the bridge's wire.
    const MAX_POST: usize = 192 * 1024;
    pub(super) const MAX_HEADER: usize = MAX_POST * 12 + 1;
    pub(super) const MAX_FRAMES_PER_SEC: usize = 160;
    pub(super) const MAX_MESSAGES_PER_SEC: usize = 512;
    pub(super) const MAX_BYTES_PER_SEC: usize = 8 * 1024 * 1024;

    /// Per-second receive-loop rate guard: allows native 120 Hz OLED bursts
    /// with headroom (up to 160 frames/s) while still stopping runaway redraw
    /// loops, tiny-message floods, and very large repeated posts.
    pub(super) const fn exceeds_receive_rate(frames: usize, messages: usize, bytes: usize) -> bool {
        frames > MAX_FRAMES_PER_SEC || messages > MAX_MESSAGES_PER_SEC || bytes > MAX_BYTES_PER_SEC
    }

    pub(super) fn size(boot: &Value) -> Result<[usize; 2], Error> {
        let w = boot["width"].as_u64().filter(|n| (260..=1920).contains(n));
        let h = boot["height"].as_u64().filter(|n| (200..=1200).contains(n));
        if boot["action"] != "boot" || !boot["data"]["source"].is_string() || !boot["data"]["name"].is_string() {
            return Err(Error::Command);
        }
        Ok([w.ok_or(Error::Command)? as usize, h.ok_or(Error::Command)? as usize])
    }

    pub(super) fn write_line(value: &Value, out: &mut Vec<u8>) -> Result<(), Error> {
        // Bound the escaped representation while serializing. Checking the
        // original string length doesn't constrain JSON expansion.
        struct Buffer<'a>(&'a mut Vec<u8>);
        impl io::Write for Buffer<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if bytes.len() >= MAX_LINE - self.0.len() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        out.clear();
        let mut buf = Buffer(out);
        serde_json::to_writer(&mut buf, value).map_err(|_| Error::Command)?;
        out.push(b'\n');
        Ok(())
    }

    pub(super) fn line(value: &Value) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        write_line(value, &mut out)?;
        Ok(out)
    }

    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    pub(super) struct FrameSignature {
        len: usize,
        hash_a: u64,
        hash_b: u64,
    }

    impl FrameSignature {
        pub(super) fn of(bytes: &[u8]) -> Self {
            const FNV_OFFSET_A: u64 = 0xcbf2_9ce4_8422_2325;
            const FNV_PRIME_A: u64 = 0x0000_0100_0000_01b3;
            const FNV_OFFSET_B: u64 = 0x9e37_79b9_7f4a_7c15;
            const FNV_PRIME_B: u64 = 0xbf58_476d_1ce4_e5b9;
            let mut hash_a = FNV_OFFSET_A;
            let mut hash_b = FNV_OFFSET_B;
            for &byte in bytes {
                hash_a ^= u64::from(byte);
                hash_a = hash_a.wrapping_mul(FNV_PRIME_A);
                hash_b = hash_b.rotate_left(7) ^ u64::from(byte);
                hash_b = hash_b.wrapping_mul(FNV_PRIME_B);
            }
            Self { len: bytes.len(), hash_a, hash_b }
        }
    }

    #[derive(Default)]
    pub(super) struct FrameDeduplicator {
        last: Option<([usize; 2], u64, FrameSignature)>,
    }

    impl FrameDeduplicator {
        pub(super) const fn new() -> Self {
            Self { last: None }
        }

        /// Returns `None` when `png` matches the last successfully decoded
        /// frame in the same visible visit, avoiding redundant PNG decodes and GPU uploads.
        pub(super) fn check(&self, size: [usize; 2], epoch: u64, png: &[u8]) -> Option<FrameSignature> {
            let sig = FrameSignature::of(png);
            if self.last == Some((size, epoch, sig)) { None } else { Some(sig) }
        }

        pub(super) fn record(&mut self, size: [usize; 2], epoch: u64, sig: FrameSignature) {
            self.last = Some((size, epoch, sig));
        }
    }

    #[derive(Default)]
    pub(super) struct DecodeBuffers {
        pub(super) png: Vec<u8>,
        pub(super) pixels: Vec<u8>,
    }

    impl DecodeBuffers {
        const MAX_RETAINED_PNG: usize = 1024 * 1024;
        const MAX_RETAINED_PIXELS: usize = 4 * 1024 * 1024;

        pub(super) fn trim(&mut self) {
            if self.png.capacity() > Self::MAX_RETAINED_PNG {
                self.png.clear();
                self.png.shrink_to(Self::MAX_RETAINED_PNG);
            }
            if self.pixels.capacity() > Self::MAX_RETAINED_PIXELS {
                self.pixels.clear();
                self.pixels.shrink_to(Self::MAX_RETAINED_PIXELS);
            }
        }
    }

    pub(super) enum Header {
        Message(Value),
        Frame(usize, u64),
    }

    pub(super) fn header(line: &[u8]) -> Result<Header, Error> {
        if line.len() > MAX_HEADER || line.last() != Some(&b'\n') {
            return Err(Error::Protocol);
        }
        // Do not grant the entire 12x escape allowance to arbitrary JSON
        // structure. Every UTF-16 escape needs at least half a posted scalar.
        // Bound that lower estimate before allocating a serde_json tree.
        if line.len() > MAX_POST + 1 {
            let mut rest = &line[..line.len() - 1];
            let mut units = 0;
            while !rest.is_empty() {
                let (width, cost) = match rest {
                    [b'\\', b'u', _, _, _, _, ..] => (6, 1),
                    [b'\\', _, ..] => (2, 2),
                    _ => (1, 2),
                };
                units += cost;
                if units > MAX_POST * 2 {
                    return Err(Error::Protocol);
                }
                rest = &rest[width..];
            }
        }
        let meta: Value = serde_json::from_slice(line).map_err(|_| Error::Protocol)?;
        match meta["type"].as_str() {
            Some("frame") => {
                let fields = meta.as_object().ok_or(Error::Protocol)?;
                let count = fields.get("bytes").and_then(Value::as_u64)
                    .filter(|n| (1..=MAX_PNG as u64).contains(n))
                    .ok_or(Error::Protocol)?;
                // The old exact header can only witness the initial mount.
                // A resumed visit requires the bridge's explicit show epoch.
                let epoch = match (fields.len(), fields.get("visibilityEpoch")) {
                    (2, None) => 0,
                    (3, Some(epoch)) => epoch.as_u64()
                        .filter(|n| *n > 0 && *n % 2 == 0)
                        .ok_or(Error::Protocol)?,
                    _ => return Err(Error::Protocol),
                };
                Ok(Header::Frame(count as usize, epoch))
            }
            Some(
                "call"
                    | "cancel"
                    | "service"
                    | "storage_sync"
                    | "back"
                    | "close"
                    | "keyboard"
                    | "mounted"
                    | "error"
                    | "warning"
                    | "bridge_open"
                    | "bridge_send"
                    | "bridge_close",
            ) => {
                Ok(Header::Message(meta))
            }
            _ => Err(Error::Protocol),
        }
    }

    fn check_png(png: &[u8], [w, h]: [usize; 2]) -> Result<(), Error> {
        // GTK sends one non-interlaced RGB(A)8 image. Reject a mismatching
        // IHDR before the codec allocates anything based on the file.
        if !(45..=MAX_PNG).contains(&png.len())
            || png[..16] != *b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
            || png[16..20] != (w as u32).to_be_bytes()
            || png[20..24] != (h as u32).to_be_bytes()
            || png[24] != 8
            || !matches!(png[25], 2 | 6)
            || png[26..29] != [0, 0, 0]
        {
            return Err(Error::Frame);
        }
        // The image decoder can finish at IDAT. Validate the rest of the
        // framing too, excluding APNG, truncation and concatenated images.
        let mut rest = &png[33..];
        let mut pixels = false;
        for _ in 0..4096 {
            if rest.len() < 12 {
                break;
            }
            let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            if n > rest.len() - 12 {
                break;
            }
            match &rest[4..8] {
                b"IDAT" => pixels = true,
                b"IHDR" | b"acTL" | b"fcTL" | b"fdAT" => break,
                b"IEND" => {
                    if pixels && rest == b"\0\0\0\0IEND\xaeB\x60\x82" {
                        return Ok(());
                    }
                    break;
                }
                _ => {}
            }
            rest = &rest[12 + n..];
        }
        Err(Error::Frame)
    }

    pub(super) fn decode_into(png: &[u8], size: [usize; 2], scratch: &mut Vec<u8>) -> Result<egui::ColorImage, Error> {
        check_png(png, size)?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(1920);
        limits.max_image_height = Some(1200);
        limits.max_alloc = Some(16 * 1024 * 1024);
        let decoder = PngDecoder::with_limits(Cursor::new(png), limits).map_err(|_| Error::Frame)?;
        let color = decoder.color_type();
        if decoder.dimensions() != (size[0] as u32, size[1] as u32) || !matches!(color, ColorType::Rgb8 | ColorType::Rgba8) {
            return Err(Error::Frame);
        }
        let total = decoder.total_bytes() as usize;
        scratch.resize(total, 0);
        decoder.read_image(scratch).map_err(|_| Error::Frame)?;
        Ok(if color == ColorType::Rgb8 {
            egui::ColorImage::from_rgb(size, scratch)
        } else {
            egui::ColorImage::from_rgba_unmultiplied(size, scratch)
        })
    }

    #[cfg(test)]
    pub(super) fn decode(png: &[u8], size: [usize; 2]) -> Result<egui::ColorImage, Error> {
        let mut scratch = Vec::new();
        decode_into(png, size, &mut scratch)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Error, Event, PaintFrame, Receiver, Sender, Value, codec};
    use std::{path::PathBuf, process::Stdio, time::Duration};
    use tokio::{
        io::{self, AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        process::{Child, ChildStdin, ChildStdout, Command},
        sync::oneshot,
        task::spawn_blocking,
        time::{Instant, timeout, timeout_at},
    };

    // Outer safety net for host/runtime.rs: the first native prompt can
    // arrive up to 12 s into boot, then extend the entry deadline once by
    // 110 s. Quiet boots still fail at 12 s in the host, partial packets at IO.
    const STARTUP: Duration = Duration::from_secs(125);
    const IO: Duration = Duration::from_secs(5);
    // Leave the host time to observe forcible cleanup within its 3 s wait.
    const GRACE: Duration = Duration::from_secs(2);

    pub(super) async fn launch(path: PathBuf, boot: Value, input: Receiver<Value>, output: Sender<Event>) -> Result<(), Error> {
        // Dropping/aborting the caller drops live. The separate owner stays
        // alive to kill AND wait for its child, including during a stuck write.
        let (live, mut cancelled) = oneshot::channel::<()>();
        let owner = tokio::spawn(async move {
            if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                return Err(Error::Unavailable);
            }
            let prepare = spawn_blocking(move || Ok::<_, Error>((codec::size(&boot)?, codec::line(&boot)?)));
            let (size, initial) = tokio::select! {
                biased;
                _ = &mut cancelled => return Err(Error::Cancelled),
                _ = output.closed() => return Ok(()),
                result = prepare => result.map_err(|_| Error::Command)??,
            };
            // start-host execs bwrap --unshare-all --die-with-parent. No
            // plugin-controlled command, inherited environment or stderr.
            let mut child = Command::new("/bin/sh")
                .arg(path)
                .current_dir("/")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LANG", "C.UTF-8")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| Error::Unavailable)?;
            let result = tokio::select! {
                biased;
                _ = &mut cancelled => Err(Error::Cancelled),
                outcome = interact(&mut child, initial, size, input, &output) => outcome,
            };
            if child.id().is_some() {
                let _ = child.start_kill();
                child.wait().await.map_err(|_| Error::Exited)?;
            }
            result
        });
        let result = owner.await;
        drop(live);
        result.map_err(|_| Error::Exited)?
    }

    async fn interact(
        child: &mut Child,
        initial: Vec<u8>,
        size: [usize; 2],
        input: Receiver<Value>,
        output: &Sender<Event>,
    ) -> Result<(), Error> {
        let mut writer = child.stdin.take().ok_or(Error::Unavailable)?;
        let mut reader = BufReader::with_capacity(16 * 1024, child.stdout.take().ok_or(Error::Unavailable)?);
        // Both directions must keep making progress when a backend reply
        // crosses a large PNG. Never cancel a partial read to send a command.
        let requested = tokio::select! {
            biased;
            result = commands(&mut writer, initial, input, output) => match result {
                Ok(()) => true,
                Err(Error::Exited) => false,
                Err(error) => return Err(error),
            },
            status = child.wait() => return exit_result(status, false),
            result = receive(&mut reader, size, output) => match result {
                Err(Error::Exited) => false,
                other => return other,
            },
        };
        // Pipe EOF may precede waitpid. Reap within the same close budget
        // before the owner forcibly kills a still-running helper.
        timeout(GRACE, dispose(child, writer, &mut reader, requested))
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn commands(
        writer: &mut ChildStdin,
        initial: Vec<u8>,
        mut input: Receiver<Value>,
        output: &Sender<Event>,
    ) -> Result<(), Error> {
        const MAX_RETAINED_CMD: usize = 64 * 1024;
        async fn send(writer: &mut ChildStdin, bytes: &[u8]) -> Result<(), Error> {
            timeout(IO, writer.write_all(bytes))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|_| Error::Exited)
        }
        send(writer, &initial).await?;
        drop(initial);
        let mut cmd_buf = Vec::with_capacity(256);
        loop {
            let cmd = tokio::select! {
                biased;
                _ = output.closed() => return Ok(()),
                command = input.recv() => match command {
                    None => return Ok(()),
                    Some(value) => value,
                },
            };
            match cmd["action"].as_str() {
                Some("dispose") => return Ok(()),
                Some("reply" | "emit" | "visible" | "key" | "pointer" | "input" | "update" | "bridge") => {
                    codec::write_line(&cmd, &mut cmd_buf)?;
                    send(writer, &cmd_buf).await?;
                    if cmd_buf.capacity() > MAX_RETAINED_CMD {
                        cmd_buf.clear();
                        cmd_buf.shrink_to(MAX_RETAINED_CMD);
                    }
                }
                _ => return Err(Error::Command),
            }
        }
    }

    fn exit_result(status: io::Result<std::process::ExitStatus>, sent: bool) -> Result<(), Error> {
        match status.ok().and_then(|s| s.code()) {
            Some(0) if sent => Ok(()),
            Some(code @ 72..=75) => Err(Error::Bridge(code as u8)),
            _ => Err(Error::Exited),
        }
    }

    async fn dispose(
        child: &mut Child, mut writer: ChildStdin, reader: &mut BufReader<ChildStdout>, requested: bool,
    ) -> Result<(), Error> {
        // A renderer blocked in send(frame) cannot reach its input handler
        // until we drain stdout. Discard even incomplete packets without
        // allocating images or depending on space in the host event queue.
        let finish = async {
            let sent = requested && writer.write_all(b"{\"action\":\"dispose\"}\n").await.is_ok();
            drop(writer);
            exit_result(child.wait().await, sent)
        };
        tokio::pin!(finish);
        let mut sink = io::sink();
        tokio::select! {
            result = &mut finish => result,
            _ = io::copy(reader, &mut sink) => finish.await,
        }
    }

    async fn packet<R: AsyncBufRead + Unpin>(
        reader: &mut R,
        line: &mut Vec<u8>,
        buffers: &mut codec::DecodeBuffers,
        dedup: &mut codec::FrameDeduplicator,
        size: [usize; 2],
    ) -> Result<Option<Event>, Error> {
        // Time out partial packets, never a quiet already-rendered page.
        if reader.fill_buf().await.map_err(|_| Error::Exited)?.is_empty() {
            return Err(Error::Exited);
        }
        timeout(IO, async {
            line.clear();
            let mut capped = (&mut *reader).take(codec::MAX_HEADER as u64 + 1);
            capped.read_until(b'\n', line).await.map_err(|_| Error::Protocol)?;
            match codec::header(line)? {
                codec::Header::Message(value) => Ok(Some(Event::Message(value))),
                codec::Header::Frame(n, epoch) => {
                    buffers.png.resize(n, 0);
                    reader.read_exact(&mut buffers.png).await.map_err(|_| Error::Protocol)?;
                    let Some(sig) = dedup.check(size, epoch, &buffers.png) else {
                        buffers.trim();
                        return Ok(None);
                    };
                    // One outstanding decode per renderer. Even on a
                    // current-thread runtime no UI thread decodes pixels.
                    let mut owned = std::mem::take(buffers);
                    let (owned, decoded) = spawn_blocking(move || {
                        let res = codec::decode_into(&owned.png, size, &mut owned.pixels);
                        (owned, res)
                    })
                    .await
                    .map_err(|_| Error::Frame)?;
                    *buffers = owned;
                    buffers.trim();
                    let pixels = decoded?;
                    dedup.record(size, epoch, sig);
                    Ok(Some(Event::Frame(PaintFrame::new(pixels, epoch))))
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    pub(super) async fn receive<R: AsyncBufRead + Unpin>(reader: &mut R, size: [usize; 2], output: &Sender<Event>) -> Result<(), Error> {
        const MAX_RETAINED_LINE: usize = 64 * 1024;
        let first_frame = Instant::now() + STARTUP;
        let mut ready = false;
        let mut line = Vec::with_capacity(512);
        let mut buffers = codec::DecodeBuffers::default();
        let mut dedup = codec::FrameDeduplicator::new();
        let (mut since, mut messages, mut frames, mut bytes) = (Instant::now(), 0, 0, 0);
        loop {
            let next = packet(reader, &mut line, &mut buffers, &mut dedup, size);
            let event = if ready {
                next.await?
            } else {
                timeout_at(first_frame, next).await.map_err(|_| Error::Timeout)??
            };
            if since.elapsed() >= Duration::from_secs(1) {
                (since, messages, frames, bytes) = (Instant::now(), 0, 0, 0);
            }
            match &event {
                Some(Event::Frame(_)) => {
                    ready = true;
                    frames += 1;
                }
                Some(Event::Message(_)) => {
                    messages += 1;
                    bytes += line.len();
                    if line.capacity() > MAX_RETAINED_LINE {
                        line.clear();
                        line.shrink_to(4096);
                    }
                }
                None => {
                    frames += 1;
                }
            }
            // Well above the bridge's 120 Hz dirty-page coalescing (8 ms),
            // leaving burst headroom (up to 160 frames/s) while still bounding
            // runaway redraw loops, tiny-message floods, and repeated huge posts.
            if codec::exceeds_receive_rate(frames, messages, bytes) {
                return Err(Error::Protocol);
            }
            let Some(event) = event else {
                continue;
            };
            if timeout(IO, output.send(event)).await.map_err(|_| Error::Timeout)?.is_err() {
                // The writer notices output.closed() between complete
                // commands. Drain while any in-flight write finishes.
                let _ = io::copy(reader, &mut io::sink()).await;
                return Err(Error::Exited);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
    use serde_json::json;

    const SIZE: [usize; 2] = [260, 200];

    fn boot() -> Value {
        json!({
            "action":"boot", "width":SIZE[0], "height":SIZE[1],
            "data":{"name":"Test","language":"schinese","source":"export default () => ({content: window.React.createElement('button', null, '测试')});\n"}
        })
    }

    fn png(alpha: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        let (pixel, kind) = if alpha {
            (&[20, 40, 80, 128][..], ExtendedColorType::Rgba8)
        } else {
            (&[20, 40, 80][..], ExtendedColorType::Rgb8)
        };
        PngEncoder::new(&mut bytes)
            .write_image(&pixel.repeat(SIZE[0] * SIZE[1]), SIZE[0] as u32, SIZE[1] as u32, kind)
            .unwrap();
        bytes
    }

    #[test]
    fn boot_enforces_bridge_bounds_and_json_wire_size() {
        let mut value = boot();
        assert_eq!(codec::size(&value), Ok(SIZE));
        value["width"] = json!(1920);
        value["height"] = json!(1200);
        assert_eq!(codec::size(&value), Ok([1920, 1200]));
        for (field, bad) in [
            ("action", json!("reply")),
            ("data", json!({})),
            ("width", json!(259)),
            ("height", json!(199)),
            ("width", json!(1921)),
            ("height", json!(1201)),
            ("width", json!(260.5)),
            ("height", json!("200")),
        ] {
            let mut value = boot();
            value[field] = bad;
            assert_eq!(codec::size(&value), Err(Error::Command));
        }
        value["data"]["source"] = json!("\"\n{\"action\":\"dispose\"}\n\u{2028}");
        let encoded = codec::line(&value).unwrap();
        assert_eq!(encoded.iter().filter(|&&c| c == b'\n').count(), 1);
        assert_eq!(serde_json::from_slice::<Value>(&encoded).unwrap(), value);
        value["data"]["source"] = json!("\0".repeat(1_400_000));
        assert_eq!(codec::line(&value).err(), Some(Error::Command));
    }

    #[test]
    fn only_complete_bounded_headers_enter_the_wire() {
        for bad in [
            "[]\n",
            "}\n",
            r#"{"type":"back"}"#,
            "{\"type\":\"dirty\"}\n",
            "{\"type\":\"frame\",\"bytes\":0}\n",
            "{\"type\":\"frame\",\"bytes\":-1}\n",
            "{\"type\":\"frame\",\"bytes\":1.5}\n",
            "{\"type\":\"frame\",\"bytes\":\"1\"}\n",
            "{\"type\":\"frame\",\"bytes\":6291457}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"other\":1}\n",
        ] {
            assert_eq!(codec::header(bad.as_bytes()).err(), Some(Error::Protocol));
        }
        assert!(matches!(
            codec::header(b"{\"type\":\"frame\",\"bytes\":6291456}\n"),
            Ok(codec::Header::Frame(codec::MAX_PNG, 0))
        ));
        for bad in [
            "{\"type\":\"frame\",\"bytes\":1,\"visibilityEpoch\":0}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"visibilityEpoch\":1}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"visibilityEpoch\":-2}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"visibilityEpoch\":2.0}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"visibilityEpoch\":true}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"visibilityEpoch\":\"2\"}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"visibilityEpoch\":2,\"other\":0}\n",
        ] {
            assert_eq!(codec::header(bad.as_bytes()).err(), Some(Error::Protocol));
        }
        assert!(matches!(
            codec::header(b"{\"type\":\"frame\",\"bytes\":21,\"visibilityEpoch\":2}\n"),
            Ok(codec::Header::Frame(21, 2))
        ));
        assert!(matches!(codec::header(b"{\"type\":\"call\",\"id\":5}\n"), Ok(codec::Header::Message(v)) if v["id"] == 5));
        assert_eq!(
            codec::header(&vec![b'\n'; codec::MAX_HEADER + 1]).err(),
            Some(Error::Protocol)
        );
    }

    #[test]
    fn unicode_expansion_is_not_an_unbounded_ascii_allowance() {
        let warning = |message: String| format!("{{\"type\":\"warning\",\"message\":\"{message}\"}}\n");
        let expanded = warning(r"\ud83d\ude00".repeat(20_000));
        assert!(matches!(codec::header(expanded.as_bytes()), Ok(codec::Header::Message(_))));
        let excessive = warning("x".repeat(192 * 1024));
        assert_eq!(codec::header(excessive.as_bytes()).err(), Some(Error::Protocol));
    }

    #[test]
    fn decode_matches_size_color_and_complete_single_png() {
        for alpha in [false, true] {
            let png = png(alpha);
            let pixels = codec::decode(&png, SIZE).unwrap();
            assert_eq!(pixels.size, SIZE);
            let a = if alpha { 128 } else { 255 };
            assert_eq!(pixels.pixels[0], egui::Color32::from_rgba_unmultiplied(20, 40, 80, a));
            assert!(codec::decode(&png, [261, 200]).is_err());
            assert!(codec::decode(&png[..png.len() - 1], SIZE).is_err());
            assert!(codec::decode(&png.repeat(2), SIZE).is_err());
            for range in [0..8, 16..20, 24..29, 33..37] {
                let mut corrupt = png.clone();
                corrupt[range].fill(0xff);
                assert_eq!(codec::decode(&corrupt, SIZE).err(), Some(Error::Frame));
            }
        }
    }

    #[test]
    fn frame_deduplication_and_reusable_buffers_avoid_redundant_work() {
        let rgb = png(false);
        let rgba = png(true);
        let mut dedup = codec::FrameDeduplicator::new();

        // First frame must decode; once recorded, an identical frame is skipped.
        let sig_rgb = dedup.check(SIZE, 0, &rgb).expect("first frame must decode");
        assert!(dedup.check(SIZE, 0, &rgb).is_some(), "unrecorded frame must not deduplicate");
        dedup.record(SIZE, 0, sig_rgb);
        assert_eq!(dedup.check(SIZE, 0, &rgb), None, "identical consecutive frame must be skipped");

        // A changed frame decodes, and reverting to the previous frame also decodes.
        let sig_rgba = dedup.check(SIZE, 0, &rgba).expect("changed frame must decode");
        assert_ne!(sig_rgb, sig_rgba);
        dedup.record(SIZE, 0, sig_rgba);
        assert_eq!(dedup.check(SIZE, 0, &rgba), None);
        assert_eq!(dedup.check(SIZE, 0, &rgb), Some(sig_rgb));

        // Reusable decode scratch and command buffers retain capacity across calls.
        let mut scratch = Vec::new();
        let first = codec::decode_into(&rgba, SIZE, &mut scratch).unwrap();
        let cap_after_first = scratch.capacity();
        assert!(cap_after_first >= SIZE[0] * SIZE[1] * 4);
        let second = codec::decode_into(&rgba, SIZE, &mut scratch).unwrap();
        assert_eq!(first.pixels[0], second.pixels[0]);
        assert_eq!(scratch.capacity(), cap_after_first);

        let mut cmd_buf = Vec::with_capacity(256);
        let cmd_cap = cmd_buf.capacity();
        codec::write_line(&json!({"action":"key","data":"down"}), &mut cmd_buf).unwrap();
        assert_eq!(cmd_buf.capacity(), cmd_cap);
        assert_eq!(cmd_buf.last(), Some(&b'\n'));
        codec::write_line(&json!({"action":"key","data":"accept"}), &mut cmd_buf).unwrap();
        assert_eq!(cmd_buf.capacity(), cmd_cap);

        // Oversized decode buffers shrink back to retention ceilings.
        let mut buffers = codec::DecodeBuffers {
            png: Vec::with_capacity(2 * 1024 * 1024),
            pixels: Vec::with_capacity(6 * 1024 * 1024),
        };
        buffers.trim();
        assert!(buffers.png.capacity() <= 1024 * 1024);
        assert!(buffers.pixels.capacity() <= 4 * 1024 * 1024);
    }

    #[test]
    fn layout_bounds_and_handheld_1080p_150pct_ergonomics() {
        use presentation::{FocusMetrics, clamp_bridge_size, fit_in_drawer, qam_surface_size};

        assert_eq!(clamp_bridge_size(100.0, 50.0), [260, 200]);
        assert_eq!(clamp_bridge_size(4000.0, 2500.0), [1920, 1200]);
        assert_eq!(clamp_bridge_size(f32::NAN, f32::INFINITY), [260, 200]);

        // 1080p@150% handheld QAM drawer: logical 380x620 fits within bridge & QAM bounds.
        let surface = qam_surface_size(380.0, 620.0);
        assert_eq!(surface, [380, 620]);
        assert_eq!(qam_surface_size(120.0, 100.0), [325, 200]);
        assert_eq!(qam_surface_size(1280.0, 1500.0), [768, 1120]);

        let metrics = FocusMetrics::for_scale(1.5);
        assert!(metrics.padding >= 16.0);
        assert!(metrics.min_target_height >= 64.0);
        assert!((2.0..=4.0).contains(&metrics.focus_ring_width));
        assert!((2.0..=4.0).contains(&metrics.focus_ring_outset));
        assert!(metrics.scroll_focus_margin >= 24.0);

        let clip = egui::Rect::from_min_size(egui::pos2(900.0, 0.0), egui::vec2(380.0, 720.0));
        let fitted = fit_in_drawer(clip, 72.0, surface, 1.5, presentation::DrawerEdges::FocusInset);
        let inset = metrics.focus_inset();
        assert!(fitted.left() >= clip.left() + inset - 0.01);
        assert!(fitted.right() <= clip.right() - inset + 0.01);
        assert!(fitted.top() >= clip.top() + inset - 0.01);
        assert!(fitted.bottom() <= clip.bottom() - metrics.bottom_margin + 0.01);
        let aspect_in = surface[0] as f32 / surface[1] as f32;
        let aspect_out = fitted.width() / fitted.height();
        assert!((aspect_in - aspect_out).abs() < 0.01);
    }

    #[test]
    fn exhausted_drawer_has_no_surface_below_safe_floor() {
        use presentation::{FocusMetrics, fit_in_drawer};
        let clip = egui::Rect::from_min_size(egui::pos2(5.0, 0.0), egui::vec2(380.0, 720.0));
        let m = FocusMetrics::for_scale(1.5);
        let rect = fit_in_drawer(clip, 800.0, [400, 320], 1.5, presentation::DrawerEdges::FocusInset);
        assert_eq!(rect.height(), 0.0);
        assert!(rect.bottom() + m.focus_inset() <= clip.bottom() - m.bottom_margin + 0.01);
    }

    #[test]
    fn loading_error_and_retry_fallback_rendering_state() {
        use presentation::{RenderPhase, ViewPresentation};

        let mut view = ViewPresentation::new();
        assert_eq!(view.phase(), RenderPhase::Loading { mounted: false, step: 0 });

        // Immediate clean visual loading state (non-blank, distinct accent pixels).
        let img = view.fallback_image(SIZE).expect("loading phase must render fallback");
        assert_eq!(img.size, SIZE);
        assert!(img.pixels.iter().any(|p| *p != img.pixels[0]), "loading surface must not be blank");
        let ptr_before = img.pixels.as_ptr();

        // Repeated request in the same phase/size hits cache without reallocating.
        let cached = view.fallback_image(SIZE).unwrap();
        assert_eq!(cached.pixels.as_ptr(), ptr_before);

        // Advancing loading step & mounted flag updates pixels in-place.
        view.on_mounted();
        view.advance_loading();
        assert_eq!(view.phase(), RenderPhase::Loading { mounted: true, step: 1 });
        let updated = view.fallback_image(SIZE).unwrap();
        assert_eq!(updated.pixels.as_ptr(), ptr_before);

        // First live frame transitions to Ready and drops fallback memory.
        view.on_frame();
        assert_eq!(view.phase(), RenderPhase::Ready);
        assert!(view.fallback_image(SIZE).is_none());

        // Error state classifies retryability and paints a crisp fallback surface.
        view.on_error(Error::Timeout);
        assert_eq!(view.phase(), RenderPhase::Failed { error: Error::Timeout, retryable: true });
        let err_img = view.fallback_image([100, 50]).expect("error phase must render fallback");
        assert_eq!(err_img.size, [260, 200], "fallback dimensions must clamp to bridge bounds");
        assert!(err_img.pixels.iter().any(|p| *p != err_img.pixels[0]));

        assert!(!Error::Cancelled.is_retryable());
        assert!(Error::Frame.is_retryable());
        assert!(Error::Bridge(74).is_retryable());
        #[cfg(not(target_os = "linux"))]
        assert!(!Error::Unsupported.is_retryable());

        // Retry resets cleanly back to Loading.
        view.on_retry();
        assert_eq!(view.phase(), RenderPhase::Loading { mounted: false, step: 0 });
    }

    #[test]
    fn scroll_clamping_and_smooth_scroll_into_view() {
        use presentation::ScrollViewport;

        // Content shorter than viewport clamps to 0.
        let mut short = ScrollViewport::new(600.0, 320.0, 1.5);
        assert_eq!(short.max_offset(), 0.0);
        short.scroll_by(120.0);
        assert_eq!(short.target(), 0.0);

        // Clamping lower, upper, and non-finite deltas.
        let mut scroll = ScrollViewport::new(500.0, 1200.0, 1.5);
        assert_eq!(scroll.max_offset(), 700.0);
        scroll.scroll_by(-80.0);
        assert_eq!(scroll.target(), 0.0);
        scroll.scroll_by(2000.0);
        assert_eq!(scroll.target(), 700.0);
        scroll.scroll_by(f32::NAN);
        scroll.scroll_by(f32::INFINITY);
        assert_eq!(scroll.target(), 700.0);

        // Scroll-into-view keeps focus margin clear of top/bottom clip edges.
        scroll.scroll_by(-700.0);
        scroll.ensure_visible(620.0, 680.0);
        assert!(scroll.target() > 180.0 && scroll.target() <= scroll.max_offset());
        // Smooth step converges and settles to target without endless repaints.
        let mut animating = true;
        for _ in 0..120 {
            animating = scroll.step(1.0 / 60.0);
            if !animating {
                break;
            }
        }
        assert!(!animating, "scroll animation must settle cleanly");
        assert_eq!(scroll.offset(), scroll.target());

        // Scrolling back up for an item near top leaves top focus margin visible.
        scroll.ensure_visible(40.0, 96.0);
        assert!(scroll.target() <= 40.0);

        // Shrinking content height immediately re-clamps offset & target.
        scroll.scroll_by(700.0);
        let _ = scroll.step(0.1);
        scroll.set_bounds(500.0, 600.0);
        assert_eq!(scroll.max_offset(), 100.0);
        assert!(scroll.offset() <= 100.0);
        assert!(scroll.target() <= 100.0);
    }

    #[test]
    fn steam_panel_surface_has_no_white_or_hard_border_stroke() {
        use presentation::{STEAM_CANVAS_BG, ViewPresentation, paint_panel_surface};

        let rect = egui::Rect::from_min_size(egui::pos2(1500.0, 64.0), egui::vec2(420.0, 960.0));
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));

        for focused in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_panel_surface(ui.painter(), rect, true, focused);
            });
            textures.finish(&mut out);
            let rects: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|d| match &d.shape {
                    egui::Shape::Rect(r) => Some(r),
                    _ => None,
                })
                .collect();
            assert_eq!(rects.len(), 1, "expected a single full-width backdrop rect for focused={focused}");
            assert_eq!(rects[0].rect, rect);
            assert_eq!(rects[0].fill, STEAM_CANVAS_BG);
            assert_eq!(rects[0].stroke, egui::Stroke::NONE, "Steam Decky viewport must not draw any border stroke");
            assert_eq!(rects[0].corner_radius, egui::CornerRadius::ZERO);
            assert!(
                !out.shapes.iter().any(|d| matches!(&d.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0)),
                "regression guard: no border stroke allowed around Decky WebView in Steam skin"
            );
        }

        // Non-Steam skin paints no Steam backdrop.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_panel_surface(ui.painter(), rect, false, true);
        });
        textures.finish(&mut out);
        assert!(out.shapes.is_empty(), "non-Steam skin should not paint Steam panel surface");

        // Steam loading fallback is also borderless (no white perimeter pixels).
        let mut view = ViewPresentation::new();
        let img = view.fallback_image_for_skin(SIZE, true).expect("loading phase renders fallback");
        assert_eq!(img.pixels[0], STEAM_CANVAS_BG);
        assert_eq!(img.pixels[SIZE[0] - 1], STEAM_CANVAS_BG);
        assert!(img.pixels.iter().any(|p| *p != STEAM_CANVAS_BG), "loading progress bar remains visible");
    }

    #[test]
    fn receive_rate_guard_allows_120hz_and_blocks_over_160_fps() {
        assert_eq!(codec::MAX_FRAMES_PER_SEC, 160);
        // Native 60 Hz, 120 Hz, and exact 160 frames/s burst ceiling are permitted.
        assert!(!codec::exceeds_receive_rate(64, 0, 0));
        assert!(!codec::exceeds_receive_rate(65, 0, 0));
        assert!(!codec::exceeds_receive_rate(120, 0, 0));
        assert!(!codec::exceeds_receive_rate(160, 0, 0));
        // Exceeding 160 frames/s triggers the runaway-redraw protocol guard.
        assert!(codec::exceeds_receive_rate(161, 0, 0));
        // Message-count and byte-volume ceilings remain intact.
        assert!(!codec::exceeds_receive_rate(0, codec::MAX_MESSAGES_PER_SEC, codec::MAX_BYTES_PER_SEC));
        assert!(codec::exceeds_receive_rate(0, codec::MAX_MESSAGES_PER_SEC + 1, 0));
        assert!(codec::exceeds_receive_rate(0, 0, codec::MAX_BYTES_PER_SEC + 1));
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn unsupported_platform_never_spawns() {
        let (_, input) = tokio::sync::mpsc::channel(1);
        let (output, _) = tokio::sync::mpsc::channel(1);
        assert_eq!(run(boot(), input, output).await, Err(Error::Unsupported));
    }

    #[cfg(target_os = "linux")]
    mod pipes {
        use super::*;
        use std::{fs, path::Path, time::Duration};
        use tempfile::TempDir;
        use tokio::{
            sync::mpsc,
            task::JoinHandle,
            time::{sleep, timeout},
        };

        type Owner = JoinHandle<Result<(), Error>>;
        const WAIT: Duration = Duration::from_secs(8);

        fn fake(body: &str) -> (TempDir, Sender<Value>, Receiver<Event>, Owner) {
            let tmp = tempfile::tempdir().unwrap();
            let script = tmp.path().join("test host $' no expansion");
            let setup = r#"set -eu
dir=$(dirname -- "$0")
printf '%s\n' "$$" > "$dir/pid"
IFS= read -r first
printf '%s\n' "$first" > "$dir/boot"
printf '{"type":"mounted"}\n'
"#;
            fs::write(&script, format!("{setup}{body}")).unwrap();
            let (tx, input) = mpsc::channel(2);
            let (output, rx) = mpsc::channel(1);
            let task = tokio::spawn(linux::launch(script, boot(), input, output));
            (tmp, tx, rx, task)
        }

        fn pid_path(tmp: &TempDir) -> std::path::PathBuf {
            let pid: u32 = fs::read_to_string(tmp.path().join("pid")).unwrap().trim().parse().unwrap();
            Path::new("/proc").join(pid.to_string())
        }

        async fn mounted(rx: &mut Receiver<Event>) {
            let msg = timeout(WAIT, rx.recv()).await.unwrap();
            assert!(matches!(msg, Some(Event::Message(v)) if v["type"] == "mounted"));
        }

        async fn completed(owner: Owner, tmp: &TempDir) -> Result<(), Error> {
            let outcome = timeout(WAIT, owner).await.unwrap().unwrap();
            assert!(!pid_path(tmp).exists(), "unreaped renderer");
            outcome
        }

        fn command(tmp: &TempDir, name: &str) -> Value {
            serde_json::from_slice(&fs::read(tmp.path().join(name)).unwrap()).unwrap()
        }

        #[tokio::test]
        async fn binary_frame_and_commands_share_no_line_boundaries() {
            let (tmp, tx, mut rx, owner) = fake(
                r#"
IFS= read -r line
printf '%s\n' "$line" > "$dir/key"
cat "$dir/frame"
printf '{"type":"back"}\n'
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
"#,
            );
            mounted(&mut rx).await;
            let png = png(true);
            let mut packet = codec::line(&json!({"type":"frame","bytes":png.len()})).unwrap();
            packet.extend_from_slice(&png);
            fs::write(tmp.path().join("frame"), packet).unwrap();
            let key = json!({"action":"key","data":"back\n$HOME"});
            tx.send(key.clone()).await.unwrap();
            assert!(matches!(timeout(WAIT,rx.recv()).await.unwrap(), Some(Event::Frame(image)) if image.image.size == SIZE));
            assert!(matches!(timeout(WAIT,rx.recv()).await.unwrap(), Some(Event::Message(v)) if v["type"] == "back"));
            drop(tx);
            completed(owner, &tmp).await.unwrap();
            assert_eq!(command(&tmp, "boot"), boot());
            assert_eq!(command(&tmp, "key"), key);
            assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
        }

        #[tokio::test]
        async fn shutdown_drains_a_flood_even_with_a_full_event_queue() {
            let (tmp, tx, rx, owner) = fake(
                r#"
printf '{"type":"warning"}\n'
dd if=/dev/zero bs=65536 count=32 2>/dev/null
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
dd if=/dev/zero bs=65536 count=32 2>/dev/null
"#,
            );
            timeout(WAIT, async {
                while rx.is_empty() {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            drop(tx);
            completed(owner, &tmp).await.unwrap();
            assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
            drop(rx);
        }

        #[tokio::test]
        async fn output_disconnection_also_disposes() {
            let (tmp, _tx, mut rx, owner) = fake(
                r#"
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
"#,
            );
            mounted(&mut rx).await;
            drop(rx);
            completed(owner, &tmp).await.unwrap();
            assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
        }

        #[tokio::test]
        async fn bridge_exit_is_scoped_to_fixed_codes_before_and_after_disposal() {
            for code in [1, 71, 72, 73, 74, 75, 76] {
                let (tmp, tx, mut rx, owner) = fake(&format!("IFS= read -r end\nexit {code}\n"));
                mounted(&mut rx).await;
                drop(tx);
                let expected = if (72..=75).contains(&code) { Error::Bridge(code) } else { Error::Exited };
                assert_eq!(completed(owner, &tmp).await, Err(expected));
            }
            // Closing stdout before exit must not race an eager SIGKILL.
            for (body, expected) in [
                ("exec 1>&-\nIFS= read -r end || :\nexit 74\n", Error::Bridge(74)),
                ("exec 1>&-\nIFS= read -r end || :\nexit 0\n", Error::Exited),
            ] {
                let (tmp, _tx, mut rx, owner) = fake(body);
                mounted(&mut rx).await;
                assert_eq!(completed(owner, &tmp).await, Err(expected));
            }
        }

        #[tokio::test]
        async fn abort_reaps_the_child_without_requiring_channel_shutdown() {
            let (tmp, _tx, mut rx, owner) = fake("IFS= read -r line\n");
            mounted(&mut rx).await;
            let pid = pid_path(&tmp);
            assert!(pid.exists());
            owner.abort();
            assert!(owner.await.unwrap_err().is_cancelled());
            timeout(WAIT, async {
                while pid.exists() {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn timeout_and_bad_frame_force_a_waited_exit() {
            let stalled = async {
                let (tmp, tx, mut rx, owner) = fake(
                    r#"
mkfifo "$dir/block"
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
IFS= read -r line < "$dir/block"
"#,
                );
                mounted(&mut rx).await;
                drop(tx);
                assert_eq!(completed(owner, &tmp).await, Err(Error::Timeout));
                assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
            };
            let partial = async {
                let (tmp, _tx, mut rx, owner) = fake("printf '{\"type\":\"frame\",\"bytes\":2}\\nx'\nIFS= read -r line\n");
                mounted(&mut rx).await;
                assert_eq!(completed(owner, &tmp).await, Err(Error::Timeout));
            };
            let corrupt = async {
                let (tmp, _tx, mut rx, owner) = fake("printf '{\"type\":\"frame\",\"bytes\":2}\\nxx'\nIFS= read -r line\n");
                mounted(&mut rx).await;
                assert_eq!(completed(owner, &tmp).await, Err(Error::Frame));
            };
            tokio::join!(stalled, partial, corrupt);
        }

        #[tokio::test]
        async fn w53_resume_packet_reissues_identical_pixels_only_for_the_new_visit() {
            let png = png(false);
            let mut wire = Vec::new();
            for epoch in [0, 0, 2, 2, 4, 4] {
                let mut header = json!({"type": "frame", "bytes": png.len()});
                if epoch != 0 { header["visibilityEpoch"] = json!(epoch); }
                wire.extend(codec::line(&header).unwrap());
                wire.extend_from_slice(&png);
            }
            let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(wire));
            let (tx, mut rx) = mpsc::channel(8);
            assert_eq!(linux::receive(&mut reader, SIZE, &tx).await, Err(Error::Exited));
            let mut first = None;
            for epoch in [0, 2, 4] {
                let Ok(Event::Frame(frame)) = rx.try_recv() else { panic!("missing receipt: {epoch}") };
                assert_eq!(frame.visibility_epoch, epoch);
                assert_eq!(frame.image.size, SIZE);
                let pixel = frame.image.pixels[0];
                assert_eq!(*first.get_or_insert(pixel), pixel);
            }
            assert!(rx.try_recv().is_err());
        }

        #[tokio::test]
        async fn receive_allows_120hz_and_rejects_over_160_frames_per_second() {
            let first = png(false);
            let steady = png(true);
            let packet_bytes = |data: &[u8]| {
                let mut pkt = codec::line(&json!({"type": "frame", "bytes": data.len()})).unwrap();
                pkt.extend_from_slice(data);
                pkt
            };
            let first_pkt = packet_bytes(&first);
            let steady_pkt = packet_bytes(&steady);

            let build_stream = |count: usize, flip_last: bool| {
                let mut stream = Vec::with_capacity(count * steady_pkt.len());
                for idx in 0..count {
                    if idx == 0 || (flip_last && idx + 1 == count) {
                        stream.extend_from_slice(&first_pkt);
                    } else {
                        stream.extend_from_slice(&steady_pkt);
                    }
                }
                stream
            };

            // 120 Hz native full-rate burst is accepted cleanly until EOF.
            {
                let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(build_stream(120, false)));
                let (tx, mut rx) = mpsc::channel(4);
                assert_eq!(linux::receive(&mut reader, SIZE, &tx).await, Err(Error::Exited));
                assert!(matches!(rx.try_recv(), Ok(Event::Frame(img)) if img.image.size == SIZE));
                assert!(matches!(rx.try_recv(), Ok(Event::Frame(img)) if img.image.size == SIZE));
                assert!(rx.try_recv().is_err());
            }

            // Exact 160 frames/s burst boundary is accepted cleanly until EOF.
            {
                let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(build_stream(160, false)));
                let (tx, mut rx) = mpsc::channel(4);
                assert_eq!(linux::receive(&mut reader, SIZE, &tx).await, Err(Error::Exited));
                assert!(matches!(rx.try_recv(), Ok(Event::Frame(img)) if img.image.size == SIZE));
                assert!(matches!(rx.try_recv(), Ok(Event::Frame(img)) if img.image.size == SIZE));
                assert!(rx.try_recv().is_err());
            }

            // 161st frame inside the 1-second window is rejected with Error::Protocol.
            {
                let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(build_stream(161, true)));
                let (tx, mut rx) = mpsc::channel(4);
                assert_eq!(linux::receive(&mut reader, SIZE, &tx).await, Err(Error::Protocol));
                assert!(matches!(rx.try_recv(), Ok(Event::Frame(img)) if img.image.size == SIZE));
                assert!(matches!(rx.try_recv(), Ok(Event::Frame(img)) if img.image.size == SIZE));
                assert!(rx.try_recv().is_err(), "blocked 161st frame must not reach host output");
            }
        }

        #[tokio::test]
        #[ignore = "requires packaged libexec/decky/start-host adjacent to the test binary"]
        async fn packaged_isolated_webkit_with_synthetic_module() {
            let (tx, input) = mpsc::channel(4);
            let (output, mut rx) = mpsc::channel(2);
            let task = tokio::spawn(run(boot(), input, output));
            let interaction = async {
                let (mut mounted, mut rendered) = (false, false);
                while let Some(event) = rx.recv().await {
                    match event {
                        Event::Frame(img) => {
                            assert_eq!(img.image.size, SIZE);
                            assert!(img.image.pixels.iter().any(|p| *p != img.image.pixels[0]));
                            if !rendered {
                                rendered = true;
                                tx.send(json!({"action":"key","data":"back"})).await.unwrap();
                            }
                        }
                        Event::Message(v) if v["type"] == "mounted" => mounted = true,
                        Event::Message(v) if v["type"] == "back" => return mounted && rendered,
                        Event::Message(v) if v["type"] == "error" => return false,
                        _ => {}
                    }
                }
                false
            };
            let passed = timeout(Duration::from_secs(45), interaction).await.unwrap_or(false);
            drop(tx);
            timeout(WAIT, task).await.unwrap().unwrap().unwrap();
            assert!(passed, "expected mounted, nonblank frame and back");
        }
    }

    #[test]
    fn wave23_bridge_and_update_envelopes_serialize_cleanly() {
        let chunk = http_stream_chunk_command(42, "{\"up\":128}\n".into());
        assert_eq!(chunk["action"], "bridge");
        assert_eq!(chunk["data"]["kind"], "http_chunk");
        assert_eq!(chunk["data"]["id"], 42);
        assert!(codec::line(&chunk).is_ok());

        let close_ok = http_stream_close_command(42, None);
        assert_eq!(close_ok["action"], "bridge");
        assert_eq!(close_ok["data"]["kind"], "http_close");
        assert!(close_ok["data"].get("error").is_none());
        assert!(codec::line(&close_ok).is_ok());

        let close_err = http_stream_close_command(42, Some("stream_closed".into()));
        assert_eq!(close_err["data"]["error"], "stream_closed");
        assert!(codec::line(&close_err).is_ok());

        assert!(live_state_update_command(None, None).is_none());
        let upd = live_state_update_command(Some(":root{--gpColor-Blue:#1a9fff;}".into()), Some(true)).unwrap();
        assert_eq!(upd["action"], "update");
        assert_eq!(upd["data"]["lockScreenActive"], true);
        assert!(upd["data"]["themeCss"].as_str().unwrap().contains("--gpColor-Blue"));
        assert!(codec::line(&upd).is_ok());
    }

    #[test]
    fn m28w_status_overlay_and_scroll_shift_preserve_hit_bounds_across_scales() {
        use presentation::{DrawerEdges, TextureHitMap, fit_in_drawer};

        let surface = [400usize, 600usize];
        let size = [400u32, 600u32];
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            let full = egui::Rect::from_min_size(
                egui::pos2(48.0 * scale, 48.0 * scale),
                egui::vec2(300.0 * scale, 634.5 * scale),
            );
            let rect = fit_in_drawer(full, full.top(), surface, scale, DrawerEdges::Flush);
            let base = TextureHitMap::new(rect, full, size).expect("visible flush viewport");

            // Sub-ULP right/bottom edge stays strictly within [0, width) x [0, height).
            let edge = egui::pos2(
                f32::from_bits(rect.right().to_bits() - 1),
                f32::from_bits(rect.bottom().to_bits() - 1),
            );
            assert_eq!(base.page_pixel(edge), Some([399, 599]), "scale={scale}");

            // Docking a status banner at the bottom excludes only the banner
            // without shifting or rescaling points above it.
            let upper = egui::pos2(rect.center().x, rect.top() + rect.height() * 0.25);
            let lower = egui::pos2(rect.center().x, rect.bottom() - 10.0 * scale);
            let expected_upper = base.page_pixel(upper).expect("upper point inside viewport");
            let banner = egui::Rect::from_min_max(
                egui::pos2(rect.left(), rect.bottom() - 36.0 * scale),
                rect.max,
            );
            let covered = base.excluding(Some(banner));
            assert_eq!(covered.page_pixel(upper), Some(expected_upper), "scale={scale}");
            assert_eq!(covered.page_pixel(lower), None, "banner must block touch at scale={scale}");

            // Clearing the status banner restores the exact bottom hit target.
            let restored = base.excluding(None);
            assert!(restored.page_pixel(lower).is_some(), "scale={scale}");

            // In FocusInset mode, a status notice pushing start_y downward
            // moves the viewport so the previous top point is no longer inside.
            let before = fit_in_drawer(full, full.top() + 20.0 * scale, surface, scale, DrawerEdges::FocusInset);
            let shifted = fit_in_drawer(full, full.top() + 80.0 * scale, surface, scale, DrawerEdges::FocusInset);
            assert!(shifted.top() > before.top(), "scale={scale}");
            let before_hit = TextureHitMap::new(before, full, size).unwrap();
            let shifted_hit = TextureHitMap::new(shifted, full, size).unwrap();
            let old_top_tap = egui::pos2(before.center().x, before.top() + 4.0);
            assert!(before_hit.page_pixel(old_top_tap).is_some(), "scale={scale}");
            assert!(shifted_hit.page_pixel(old_top_tap).is_none(), "scale={scale}");
        }
    }

    #[test]
    fn w53_fitted_drawer_quad_stays_inside_fractional_drawer_edges() {
        use presentation::{DrawerEdges, TextureHitMap, fit_in_drawer};

        let scale = 1.42_f32;
        let size = [400, 600];
        // Width-limited and height-limited fits that previously overshot
        // the represented clip edge by one float step at this UI scale.
        for (width, height) in [(300.0, 634.5), (325.0, 212.5)] {
            let clip = egui::Rect::from_min_size(
                egui::pos2(48.0 * scale, 48.0 * scale),
                egui::vec2(width * scale, height * scale),
            );
            let rect = fit_in_drawer(clip, clip.top(), [400, 600], scale, DrawerEdges::Flush);
            assert!(clip.contains_rect(rect), "clip={clip:?}, quad={rect:?}");

            let hit = TextureHitMap::new(rect, clip, size).expect("painted drawer viewport");
            assert_eq!(hit.page_pixel(rect.min), Some([0, 0]));
            let inside = egui::pos2(rect.right().next_down(), rect.bottom().next_down());
            assert_eq!(hit.page_pixel(inside), Some([399, 599]));
            assert_eq!(hit.page_pixel(egui::pos2(rect.right(), inside.y)), None);
            assert_eq!(hit.page_pixel(egui::pos2(inside.x, rect.bottom())), None);
        }
    }

    #[test]
    fn m28w_scroll_viewport_restores_and_clamps_across_status_resizes() {
        use presentation::ScrollViewport;

        for scale in [1.0_f32, 1.42, 1.5] {
            let mut scroll = ScrollViewport::new(500.0, 1400.0, scale);
            scroll.scroll_by(420.0);
            for _ in 0..120 {
                if !scroll.step(1.0 / 60.0) {
                    break;
                }
            }
            assert!((scroll.offset() - 420.0).abs() < 0.5, "scale={scale}");

            // Status refresh shrinks list height: offset and target clamp cleanly.
            scroll.set_bounds(500.0, 680.0);
            assert_eq!(scroll.max_offset(), 180.0);
            assert!(scroll.offset() <= 180.0);
            assert!(scroll.target() <= 180.0);

            // List grows back and focusing a lower card scrolls it into view cleanly.
            scroll.set_bounds(500.0, 1400.0);
            scroll.ensure_visible(820.0, 880.0);
            for _ in 0..120 {
                if !scroll.step(1.0 / 60.0) {
                    break;
                }
            }
            assert_eq!(scroll.offset(), scroll.target());
            assert!(scroll.offset() > 300.0 && scroll.offset() <= scroll.max_offset());
        }
    }

    #[test]
    fn m46q_decky_painted_nested_and_slider_targets_follow_clip_and_cover() {
        use presentation::{DrawerEdges, TextureHitMap, fit_in_drawer};

        // A synthetic CSS framebuffer, with fixed document coordinates for the
        // extremal slider columns and a nested option below them.
        let [width, height] = [325usize, 352usize];
        let size = [width as u32, height as u32];
        let [left_marker, right_marker, nested_marker] =
            [egui::Color32::GREEN, egui::Color32::YELLOW, egui::Color32::LIGHT_BLUE];
        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900., 650.));
            let bounds = egui::Rect::from_min_size(
                egui::pos2(19.0 * scale, 11.0 * scale),
                egui::vec2(236.0 * scale, 310.0 * scale),
            );
            let rect = fit_in_drawer(bounds, bounds.top(), [width, height], scale, DrawerEdges::Flush);
            let [left, right, nested] = [[0, 95], [width - 1, 95], [142, 215]];
            let point = |[x, y]: [usize; 2]| {
                egui::pos2(
                    rect.left() + rect.width() * (x as f32 + 0.5) / width as f32,
                    rect.top() + rect.height() * (y as f32 + 0.5) / height as f32,
                )
            };
            let [left_pos, right_pos, nested_pos] = [point(left), point(right), point(nested)];
            let mut image = egui::ColorImage::filled([width, height], egui::Color32::BLACK);
            for ([x, y], color) in [(left, left_marker), (right, right_marker), (nested, nested_marker)] {
                image.pixels[y * width + x] = color;
            }
            let texture = ctx.load_texture("m46q-decky-css-fixture", image, egui::TextureOptions::NEAREST);
            let scrolling = egui::Rect::from_min_max(
                egui::pos2(bounds.left(), left_pos.y + 1.0), bounds.max,
            );
            let overlay = egui::Rect::from_center_size(nested_pos, egui::vec2(6.0, 6.0));
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.));
            for (clip, cover, expected) in [
                (bounds, None, [true, true, true]),
                (scrolling, None, [false, false, true]),
                (scrolling, Some(overlay), [false, false, false]),
                (bounds, None, [true, true, true]),
            ] {
                let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| {
                    let painter = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Middle, egui::Id::new("m46q-decky-paint"),
                    )).with_clip_rect(clip);
                    painter.image(texture.id(), rect, uv, egui::Color32::WHITE);
                    if let Some(cover) = cover {
                        painter.rect_filled(cover, 0.0, egui::Color32::DARK_GRAY);
                    }
                });
                textures.with_frame(&mut out, |frame, output| {
                    let hit = TextureHitMap::new(rect, clip, size).unwrap().excluding(cover);
                    assert!(output.shapes.iter().any(|shape| shape.clip_rect == clip
                        && matches!(&shape.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == texture.id())));
                    let resident = frame.image(texture.id()).expect("CSS framebuffer upload");
                    for ((pos, [x, y], color), visible) in [
                        (left_pos, left, left_marker),
                        (right_pos, right, right_marker),
                        (nested_pos, nested, nested_marker),
                    ].into_iter().zip(expected) {
                        assert_eq!(hit.page_pixel(pos), visible.then_some([x as i32, y as i32]),
                            "clip={clip:?} cover={cover:?} scale={scale}");
                        assert_eq!(resident.pixels[y * width + x], color);
                    }
                });
            }
            drop(texture);
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m55k_dropdown_refresh_uses_the_retained_quad_for_wheel_and_nested_focus() {
        use presentation::{DrawerEdges, TextureHitMap, fit_in_drawer};
        use egui::{Color32, ColorImage, Pos2, Rect, pos2, vec2};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let [w, h] = [325_usize, 352_usize];
        let mut texture = ctx.load_texture(
            "m55k-decky-reflow",
            ColorImage::filled([w, h], Color32::BLACK),
            egui::TextureOptions::NEAREST,
        );
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900., 650.));
        let focus = Color32::WHITE;
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));

        // The same managed texture moves from an empty menu to a populated
        // nested card, then back. Scrolling and reflow change the descendant
        // coordinates as well as the clipped, height-limited native quad.
        for (scale, width, height, trimmed_rows, option) in [
            (1.0, 325.0, 385.0, 0.0, None),
            (1.42, 235.0, 353.0, 35.0, Some([148, 205])),
            (1.5, 235.0, 171.0, 28.0, Some([181, 228])),
            (1.5, 235.0, 171.0, 28.0, None),
        ] {
            let bounds = Rect::from_min_size(pos2(27., 31.), vec2(width, height));
            let quad = fit_in_drawer(
                bounds, bounds.top(), [w, h], scale, DrawerEdges::FocusInset,
            );
            let clip = Rect::from_min_max(
                pos2(bounds.left(), quad.top() + trimmed_rows), bounds.max,
            );
            let mut image = ColorImage::filled([w, h], Color32::BLACK);
            if let Some([x, y]) = option {
                image.pixels[y * w + x] = focus;
            }
            texture.set(image, egui::TextureOptions::NEAREST);
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                ui.painter().with_clip_rect(clip).image(texture.id(), quad, uv, Color32::WHITE);
            });
            textures.with_frame(&mut output, |frame, out| {
                let mesh = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Mesh(m) if m.texture_id == texture.id() && shape.clip_rect == clip => Some(m),
                    _ => None,
                }).expect("current-frame texture and clip");
                let painted = mesh.calc_bounds();
                let pos = |x: f32, y: f32| {
                    pos2(painted.left() + painted.width() * x / w as f32,
                         painted.top() + painted.height() * y / h as f32)
                };
                let hit = TextureHitMap::new(quad, clip, [w as u32, h as u32]).unwrap();
                let origin = pos(174.5, 195.5);
                let end = pos(174.5, 206.5);
                assert_eq!(hit.page_pixel(origin), Some([174, 195]));
                assert_eq!(hit.page_pixel(end), Some([174, 206]));
                let css = hit.page_delta_y(end.y - origin.y);
                assert!((css - 11.).abs() < 0.001, "clip={clip:?} scale={scale} converted={css}");
                assert_eq!(hit.page_delta_y(origin.y - end.y), -css);
                if trimmed_rows > 0. {
                    assert_eq!(hit.page_pixel(pos(174.5, 10.5)), None);
                }
                let resident = frame.image(texture.id()).expect("retained frame");
                if let Some([x, y]) = option {
                    let focused = pos(x as f32 + 0.5, y as f32 + 0.5);
                    assert_eq!(hit.page_pixel(focused), Some([x as i32, y as i32]));
                    assert_eq!(resident.pixels[y * w + x], focus);
                } else {
                    assert!(!resident.pixels.contains(&focus));
                }
            });
        }
        drop(texture);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut out);
    }
    #[test]
    fn m28w_non_retryable_error_surface_omits_retry_pill() {
        use presentation::{RenderPhase, ViewPresentation};

        let pill = egui::Color32::from_rgb(56, 70, 96);
        let mut view = ViewPresentation::new();

        view.on_error(Error::Cancelled);
        assert_eq!(view.phase(), RenderPhase::Failed { error: Error::Cancelled, retryable: false });
        let cancelled_img = view.fallback_image(SIZE).expect("non-retryable error renders fallback");
        assert!(
            !cancelled_img.pixels.contains(&pill),
            "non-retryable error must not paint a retry pill button"
        );

        view.on_error(Error::Timeout);
        assert_eq!(view.phase(), RenderPhase::Failed { error: Error::Timeout, retryable: true });
        let retryable_img = view.fallback_image(SIZE).expect("retryable error renders fallback");
        assert!(
            retryable_img.pixels.contains(&pill),
            "retryable error should paint retry affordance"
        );

        view.on_frame();
        assert_eq!(view.phase(), RenderPhase::Ready);
        assert!(view.fallback_image(SIZE).is_none());
    }
}
