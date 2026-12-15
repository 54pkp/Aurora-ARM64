//! One instance per open plugin. The native header, confirmation sheet and
//! text editor never share a DOM or an input queue with plugin content.
mod runtime;
use super::super::{Dir, Press};
use super::{DrawerRows, Frame, Navigation, error_text, inventory::Plugin, paint, qa_id};
use crate::bigpicture::web_input::WebInput;
use egui::{Color32, ColorImage, Rect, TextureHandle, TextureOptions, Ui, pos2, vec2};
use i18n::t;
use runtime::Fault;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use ui::{Theme, icons, widgets as w};

enum Action {
    Page(Value),
    Decide(u64, bool),
}
struct Review {
    id: u64,
    method: String,
    args: String,
    until: Instant,
}
enum Notice {
    Ask(Review),
    Expired(u64),
    Warning(bool),
    Keyboard(Value),
    Back,
    Failure(Fault),
}
pub(super) struct Host {
    actions: mpsc::Sender<Action>,
    events: mpsc::Receiver<Notice>,
    frames: Arc<Mutex<Option<ColorImage>>>,
    image: Option<TextureHandle>,
    reviews: VecDeque<Review>,
    failure: Option<Fault>,
    size: [u32; 2],
    socket_warning: bool,
    warning: bool,
    read_only: bool,
    fixture: bool,
    probe_changed: Option<bool>,
    editor: WebInput,
    keys: Vec<Press>,
    gesture: Option<Instant>,
    pointer: Option<[i32; 2]>,
}

fn draw_size(width: f32, height: f32) -> [u32; 2] {
    // Keep the original panel's CSS pixels usable even on a scaled UI.
    let width = width.clamp(325., 768.);
    let height = height.clamp(200., 1120.);
    [width.round() as u32, height.round() as u32]
}
fn key(press: Press) -> Option<&'static str> {
    Some(match press {
        Press::A => "accept",
        Press::B => "back",
        Press::X => "x",
        Press::Y => "y",
        Press::Move(Dir::Up) => "up",
        Press::Move(Dir::Down) => "down",
        Press::Move(Dir::Right) => "right",
        Press::Move(Dir::Left) => "left",
        Press::Lt => "lt",
        Press::Rt => "rt",
        Press::Lb => "lb",
        Press::Rb => "rb",
        Press::Start => "start",
        _ => return None,
    })
}
impl Host {
    pub(super) fn start(f: &mut Frame<'_>, rows: &DrawerRows<'_>, plugin: &Plugin, info: Value, fixture: bool) -> Self {
        let size = draw_size(rows.span.span() / rows.s, (rows.clip.bottom() - rows.y) / rows.s - 82.);
        let read_only = plugin.name == "Odin3 NPU Power";
        let plugin = plugin.clone();
        let frames = Arc::new(Mutex::new(None));
        let (actions, recv) = mpsc::channel(40);
        let (send, events) = mpsc::channel(32);
        let client = runtime::Client {
            events: send,
            frames: frames.clone(),
            ctx: rows.ui.ctx().clone(),
        };
        f.app._rt.spawn(async move {
            if let Err(fault) = runtime::run(plugin, info, fixture, size, recv, &client).await {
                let _ = client.post(Notice::Failure(fault));
            }
            client.ctx.request_repaint();
        });
        Self {
            actions,
            events,
            frames,
            image: None,
            reviews: VecDeque::default(),
            failure: None,
            size,
            socket_warning: false,
            warning: false,
            read_only,
            fixture,
            probe_changed: None,
            editor: WebInput::default(),
            keys: Vec::new(),
            gesture: None,
            pointer: None,
        }
    }
    fn send(&mut self, action: Action) {
        if self.actions.try_send(action).is_err() {
            self.fail(Fault::Renderer);
        }
    }
    fn page(&mut self, action: &str, data: Value) {
        self.send(Action::Page(json!({"action":action,"data":data})));
    }
    fn fail(&mut self, fault: Fault) {
        self.failure.get_or_insert(fault);
        self.editor.cancel();
        self.events.close();
        self.image = None;
        self.reviews.clear();
    }
    fn decide(&mut self, allow: bool) {
        if let Some(r) = self.reviews.pop_front() {
            self.send(Action::Decide(r.id, allow && r.until > Instant::now()));
        }
        self.gesture = None;
    }
    pub(super) fn editing(&self) -> bool {
        self.editor.is_open()
    }
    pub(super) fn keyboard(&mut self, ui: &Ui, screen: Rect, s: f32, t: &Theme, now: f64) {
        if let Some(result) = self.editor.web_frame(ui, screen, s, t, now, &mut self.keys) {
            self.page("input", result);
        }
        self.keys.clear();
    }
    pub(super) fn input(&mut self, p: Press) -> bool {
        if p == Press::QuickAccess || self.failure.is_some() {
            return false;
        }
        if self.editing() {
            if self.keys.len() < 32 {
                self.keys.push(p);
            }
            return true;
        }
        if !self.reviews.is_empty() {
            if p == Press::B {
                self.decide(false);
                return true;
            }
            return false;
        }
        if self.image.is_none() {
            return p != Press::B;
        }
        if let Press::Scroll(delta) = p {
            self.wheel(80 * i32::from(delta));
            return true;
        }
        let Some(k) = key(p) else { return false };
        if p == Press::A {
            self.gesture = Some(Instant::now());
        }
        self.page("key", json!(k));
        true
    }
    fn wheel(&mut self, delta: i32) {
        self.page(
            "pointer",
            json!({"kind":"wheel","x":self.size[0]/2,"y":self.size[1]/2,"delta":delta.clamp(-400,400)}),
        );
    }
    #[cfg(target_arch = "aarch64")]
    pub(super) fn preview(&mut self) -> bool {
        if !self.fixture || self.image.is_none() || self.failure.is_some() || self.probe_changed.is_some() {
            return false;
        }
        self.probe_changed = Some(false);
        self.input(Press::A)
    }
    #[cfg(target_arch = "aarch64")]
    pub(super) fn label(&self) -> &'static str {
        if self.failure.is_some() {
            "plugin-error"
        } else if self.image.is_none() {
            "plugin-pending"
        } else if self.probe_changed == Some(true) {
            "plugin-changed"
        } else {
            "plugin"
        }
    }
    fn keyboard_request(&mut self, v: Value) {
        if v["cancel"] == true
            || (!self.read_only
                && self.reviews.is_empty()
                && self.gesture.take().is_some_and(|t| t.elapsed() < Duration::from_millis(1400)))
        {
            if let Some(result) = self.editor.message(&v) {
                self.page("input", result);
            }
        } else if let Some(id) = v["id"].as_u64() {
            self.page("input", json!({"id":id,"cancel":true}));
        }
    }
    fn update(&mut self, ctx: &egui::Context) -> Option<Navigation> {
        if self.failure.is_some() {
            return None;
        }
        let previous = self.reviews.front().map(|r| r.id);
        while let Ok(event) = self.events.try_recv() {
            match event {
                Notice::Back => return Some(Navigation::Back),
                Notice::Failure(f) => {
                    self.fail(f);
                    return None;
                }
                Notice::Ask(r) => {
                    self.reviews.push_back(r);
                }
                Notice::Expired(id) => self.reviews.retain(|r| r.id != id),
                Notice::Warning(socket) => {
                    self.socket_warning |= socket;
                    self.warning = true;
                }
                Notice::Keyboard(v) => self.keyboard_request(v),
            }
        }
        if self.events.is_closed() {
            self.fail(Fault::Renderer);
            return None;
        }
        let next = self.frames.lock().ok().and_then(|mut frame| frame.take());
        if let Some(frame) = next {
            if let Some(tex) = &mut self.image {
                tex.set(frame, TextureOptions::LINEAR)
            } else {
                self.image = Some(ctx.load_texture("decky-panel", frame, TextureOptions::LINEAR))
            }
            if self.probe_changed == Some(false) {
                self.probe_changed = Some(true);
            }
        }
        if previous != self.reviews.front().map(|r| r.id) {
            self.pointer = None;
            self.gesture = None;
            return Some(Navigation::Focus(if self.reviews.is_empty() {
                "decky-back"
            } else {
                "decky-deny"
            }));
        }
        None
    }

    fn point(&mut self, rows: &DrawerRows<'_>, rect: Rect) {
        if !rows.active || self.editing() {
            return;
        }
        let (pos, down, release, held, scroll) = rows.ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.primary_pressed(),
                i.pointer.primary_released(),
                i.pointer.primary_down(),
                i.smooth_scroll_delta.y,
            )
        });
        let inside = pos.is_some_and(|p| rect.intersect(rows.clip).contains(p));
        if self.pointer.is_none() && !inside {
            return;
        }
        let pt = pos
            .map(|p| {
                let p = (p - rect.min) / rect.size();
                [
                    (p.x.clamp(0., 1.) * (self.size[0] - 1) as f32).round() as i32,
                    (p.y.clamp(0., 1.) * (self.size[1] - 1) as f32).round() as i32,
                ]
            })
            .or(self.pointer);
        let Some([x, y]) = pt else { return };
        if down && inside {
            self.pointer = pt;
            self.page("pointer", json!({"kind":"down","x":x,"y":y}));
        }
        if self.pointer.is_some() {
            if release || !held {
                self.pointer = None;
                if inside {
                    self.gesture = Some(Instant::now());
                }
                self.page("pointer", json!({"kind":"up","x":x,"y":y}));
            } else if pt != self.pointer {
                self.pointer = pt;
                self.page("pointer", json!({"kind":"move","x":x,"y":y}));
            }
        }
        if inside && scroll.abs() > 0.1 {
            self.page(
                "pointer",
                json!({"kind":"wheel","x":x,"y":y,"delta":(-scroll/rows.s).clamp(-400.,400.)}),
            );
        }
    }
    fn review(&mut self, rows: &mut DrawerRows<'_>, plugin: &Plugin) -> Option<Navigation> {
        let review = self.reviews.front()?;
        rows.heading(t!("Plugin request"));
        rows.note(&t!(
            "{name} · {version}",
            name = &plugin.name,
            version = plugin.version.as_deref().unwrap_or("")
        ));
        if plugin.root {
            rows.note(t!("This plugin requests root access."));
        }
        rows.note(t!("This method may change settings. Check the method and its arguments."));
        let text = format!("{}\n{}", review.method, review.args);
        let msg = paint::wrapped(
            rows.ui.painter(),
            pos2(rows.span.min + rows.s * 4., rows.y),
            &text,
            w::font_medium(rows.s * 17.5),
            rows.theme.text,
            rows.span.span() - 8. * rows.s,
            usize::MAX,
        );
        rows.y = msg.bottom() + 16. * rows.s;
        let can_approve = Instant::now() < review.until && self.failure.is_none();
        let declined = rows.button(qa_id("decky-deny"), icons::BACK, t!("Deny"), "", false);
        let allow = can_approve && rows.button(qa_id("decky-allow"), icons::CHECK, t!("Allow once"), "", true);
        if declined || allow {
            self.decide(!declined && allow);
            return Some(Navigation::Focus(if self.reviews.is_empty() {
                "decky-back"
            } else {
                "decky-deny"
            }));
        }
        rows.ui.ctx().request_repaint_after(
            review
                .until
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(50)),
        );
        None
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, plugin: &Plugin) -> Option<Navigation> {
        if let Some(nav) = self.update(rows.ui.ctx()) {
            return Some(nav);
        }
        if !self.reviews.is_empty() && !self.editing() {
            return self.review(rows, plugin);
        }
        let status = if self.read_only { t!("Read only") } else { "" };
        if rows.button(qa_id("decky-back"), icons::BACK, &plugin.name, status, false) {
            return Some(Navigation::Back);
        }
        if let Some(err) = self.failure {
            rows.note(match err {
                Fault::Source => t!("The plugin interface could not be verified. Refresh the plugin list."),
                Fault::Renderer => t!("The isolated plugin view stopped. Reopen the plugin to try again."),
                Fault::Loader(failure) => error_text(failure),
            });
            return None;
        }
        if self.socket_warning {
            rows.note(t!("This plugin needs a separate connection. Its backend is unavailable."));
        } else if self.warning {
            rows.note(t!("Some plugin features are unavailable."));
        }
        let Some(image) = &self.image else {
            rows.note(t!("Opening plugin…"));
            return None;
        };
        let space = (rows.clip.bottom() - rows.y - 16. * rows.s).max(rows.s * 120.);
        let size = vec2(self.size[0] as f32, self.size[1] as f32);
        let fit = (rows.span.span() / size.x).min(space / size.y);
        let rect = Rect::from_min_size(pos2(rows.span.center() - size.x * fit * 0.5, rows.y), size * fit);
        rows.ui.painter().image(
            image.id(),
            rect,
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
            Color32::WHITE,
        );
        rows.y = rect.bottom();
        self.point(rows, rect);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_map_reserves_system_buttons() {
        assert_eq!(key(Press::B), Some("back"));
        assert_eq!(key(Press::A), Some("accept"));
        assert_eq!(key(Press::Rb), Some("rb"));
        assert_eq!(key(Press::Move(Dir::Down)), Some("down"));
        assert_eq!(key(Press::QuickAccess), None);
        assert_eq!(key(Press::Guide), None);
        assert_eq!(key(Press::ToggleOsk), None);
    }
    #[test]
    fn layout_has_renderer_bounds() {
        assert_eq!(draw_size(596., 694.), [596, 694]);
        assert_eq!(draw_size(144., 0.), [325, 200]);
        assert_eq!(draw_size(1200., 2000.), [768, 1120]);
    }
}
