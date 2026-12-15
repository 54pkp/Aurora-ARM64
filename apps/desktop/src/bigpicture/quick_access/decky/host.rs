//! One instance per open plugin. The native header, confirmation sheet and
//! text editor never share a DOM or an input queue with plugin content.
mod runtime;
mod touch;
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
    focused_review: Option<u64>,
    failure: Option<Fault>,
    size: [u32; 2],
    socket_warning: bool,
    warning: bool,
    read_only: bool,
    fixture: bool,
    language: String,
    probe_changed: Option<bool>,
    editor: WebInput,
    keys: Vec<Press>,
    gesture: Option<Instant>,
    pointer: Option<touch::Contact>,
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
fn local_preview(
    plugin: &Plugin,
    owner: u64,
    logged_in: bool,
    isolated: bool,
    disclosure: Option<(u64, &str, &str)>,
) -> Option<super::collection_preview::Preview> {
    let (approved_owner, name, version) = disclosure?;
    if isolated || !logged_in || plugin.root || name != plugin.name || version.is_empty()
        || plugin.version.as_deref() != Some(version)
    {
        return None;
    }
    super::collection_preview::Preview::for_view(owner, Some(approved_owner), name)
}
impl Host {
    pub(super) fn start(
        f: &mut Frame<'_>,
        rows: &DrawerRows<'_>,
        plugin: &Plugin,
        info: Value,
        fixture: bool,
        disclosure: Option<(u64, &str, &str)>,
    ) -> Self {
        let preview = local_preview(
            plugin,
            f.app.state.steam_id,
            f.app.state.phase == client::state::Phase::LoggedIn,
            fixture || f.app.demo,
            disclosure,
        );
        let size = draw_size(rows.span.span() / rows.s, (rows.clip.bottom() - rows.y) / rows.s - 82.);
        let read_only = plugin.name == "Odin3 NPU Power";
        let language = info["language"].as_str().unwrap_or_default().to_owned();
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
            if let Err(fault) = runtime::run(plugin, info, preview, fixture, size, recv, &client).await {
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
            focused_review: None,
            failure: None,
            size,
            socket_warning: false,
            warning: false,
            read_only,
            fixture,
            language,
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
    fn sync_language(&mut self, language: &str) {
        if self.fixture || self.language == language {
            return;
        }
        // This is only a caption refresh. On backpressure retry on a later
        // ordinary draw, without polling or treating a full queue as a fault.
        let update = json!({"action":"update","data":{"language":language}});
        if self.actions.try_send(Action::Page(update)).is_ok() {
            language.clone_into(&mut self.language);
        }
    }
    fn fail(&mut self, fault: Fault) {
        self.failure.get_or_insert(fault);
        self.editor.cancel();
        self.keys.clear();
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
        // A new consent sheet or changed field can be in the inbox between
        // controller polling and this frame. Consume those notices first.
        if !self.events.is_empty() {
            return true;
        }
        if self.editing() {
            if self.keys.len() < 32 {
                self.keys.push(p);
            }
            return true;
        }
        // A second press from the same input batch must not be able to click
        // an approval left selected on the previous sheet.
        if self.focused_review != self.reviews.front().map(|r| r.id) {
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
            let was_open = self.editing();
            if let Some(result) = self.editor.message(&v) {
                self.page("input", result);
            }
            if was_open != self.editing() || (self.editing() && v["cancel"] != true) {
                self.keys.clear();
            }
        } else if let Some(id) = v["id"].as_u64() {
            self.page("input", json!({"id":id,"cancel":true}));
        }
    }
    fn update(&mut self, ctx: &egui::Context) -> Option<Navigation> {
        if self.failure.is_some() {
            return None;
        }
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
        if self.events.is_closed() && self.events.is_empty() {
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
        let current = self.reviews.front().map(|r| r.id);
        if self.focused_review != current {
            self.focused_review = current;
            self.cancel_touch();
            self.gesture = None;
            return Some(Navigation::Focus(if self.reviews.is_empty() {
                "decky-back"
            } else {
                "decky-deny"
            }));
        }
        None
    }

    fn cancel_touch(&mut self) {
        self.gesture = None;
        if let Some(contact) = self.pointer.take() {
            let [x, y] = contact.last;
            self.page("pointer", json!({"kind":"cancel","x":x,"y":y}));
        }
    }

    fn point(&mut self, rows: &DrawerRows<'_>, rect: Rect) {
        if !rows.active || self.editing() {
            self.cancel_touch();
            return;
        }
        if rows.ui.ctx().current_pass_index() != 0 {
            return;
        }
        let mut next = self.pointer;
        let batch = rows
            .ui
            .input(|input| touch::collect(&mut next, input, rect, rows.clip, self.size, rows.s));
        // Never enqueue only the beginning of a batch. Keep one slot for
        // cancelling a captured contact if the renderer is falling behind.
        let reserve = usize::from(next.is_some());
        if batch.events.len() + reserve > self.actions.capacity() {
            self.cancel_touch();
            return;
        }
        self.pointer = next;
        if let Some(tap) = batch.tap {
            self.gesture = (tap && !self.read_only).then(Instant::now);
        }
        for (kind, [x, y]) in batch.events {
            self.page("pointer", json!({"kind":kind,"x":x,"y":y}));
        }
        if let Some(([x, y], delta)) = batch.wheel
            && self.actions.capacity() > reserve
        {
            self.page("pointer", json!({"kind":"wheel","x":x,"y":y,"delta":delta}));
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
        let allow = can_approve
            && self.focused_review == Some(review.id)
            && rows.button(qa_id("decky-allow").with(review.id), icons::CHECK, t!("Allow once"), "", true);
        if declined || allow {
            self.decide(!declined && allow);
            rows.ui.ctx().request_repaint();
            return None;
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
        if rows.active && self.image.is_some() {
            self.sync_language(i18n::language().steam_name());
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

    fn harness() -> (Host, mpsc::Sender<Notice>, mpsc::Receiver<Action>) {
        let (actions, input) = mpsc::channel(8);
        let (sender, events) = mpsc::channel(8);
        let host = Host {
            actions,
            events,
            frames: Arc::default(),
            image: None,
            reviews: VecDeque::new(),
            focused_review: None,
            failure: None,
            size: [400, 320],
            socket_warning: false,
            warning: false,
            read_only: false,
            fixture: true,
            language: "schinese".into(),
            probe_changed: None,
            editor: WebInput::default(),
            keys: Vec::new(),
            gesture: None,
            pointer: None,
        };
        (host, sender, input)
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn consent_is_revoked_without_a_draw_and_cannot_activate_the_picker() {
        use crate::bigpicture::{BigPicture, quick_access::{QuickAccess, Section, SECTIONS}};
        let ctx = egui::Context::default();
        let tick = |bp: &mut BigPicture, state: &client::State, focused| {
            let raw = egui::RawInput { focused, ..Default::default() };
            let _ = ctx.run_logic(&raw, |ctx| bp.guard_launcher(ctx, true, state));
        };
        for (focused, account) in [(false, 7), (true, 8)] {
            let mut state = client::State::default();
            state.phase = client::state::Phase::LoggedIn;
            state.steam_id = 7;
            let (mut host, events, actions) = harness();
            let review = Review {
                id: 1,
                method: "test".into(),
                args: "[]".into(),
                until: Instant::now() + Duration::from_secs(30),
            };
            assert!(events.try_send(Notice::Ask(review)).is_ok());
            assert!(matches!(host.update(&ctx), Some(Navigation::Focus("decky-deny"))));

            let mut bp = BigPicture::default();
            let qa = bp.quick_access.insert(QuickAccess::new(0., Section::System));
            qa.tabs = SECTIONS;
            qa.select(Section::Decky);
            qa.decky.navigate(Navigation::Open(0), &mut qa.sections[Section::Decky.index()]);
            qa.decky.bound = Some((bp.playback, None, state.steam_id, true));
            qa.decky.host = Some(host);
            tick(&mut bp, &state, true);
            let qa = bp.quick_access.as_mut().unwrap();
            qa.input(&[(Press::A, false)], 1.);
            assert!(qa.pending.press && !events.is_closed());

            state.steam_id = account;
            tick(&mut bp, &state, focused);
            assert!(events.is_closed() && actions.is_closed() && actions.is_empty());
            let qa = bp.quick_access.as_mut().unwrap();
            assert!(qa.decky.detail.is_none() && !qa.pending.press);
            qa.input(&[(Press::A, false)], 2.);
            assert!(!qa.pending.press && qa.closing.is_none());
        }
    }

    #[test]
    fn reject_then_accept_does_not_approve_the_next_request() {
        let (mut h, events, mut input) = harness();
        let ctx = egui::Context::default();
        for id in 1..=2 {
            assert!(
                events
                    .try_send(Notice::Ask(Review {
                        id,
                        method: "test".into(),
                        args: "[]".into(),
                        until: Instant::now() + Duration::from_secs(5)
                    }))
                    .is_ok()
            );
        }
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert!(h.input(Press::B));
        assert!(h.input(Press::A));
        assert!(matches!(input.try_recv(), Ok(Action::Decide(1, false))));
        assert!(input.try_recv().is_err());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(h.focused_review, Some(2));
        assert!(events.try_send(Notice::Expired(2)).is_ok());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-back"))));
        assert!(input.try_recv().is_err());
    }

    #[test]
    fn field_revocation_drops_queued_controller_input_only_for_that_editor() {
        let (mut h, _events, _input) = harness();
        let request = |id| json!({"type":"keyboard","id":id,"value":"","secret":false,"inputType":"text","selectionStart":0,"selectionEnd":0,"maxLength":-1});
        h.gesture = Some(Instant::now());
        h.keyboard_request(request(5));
        assert!(h.editing());
        assert!(h.input(Press::B));
        h.keyboard_request(json!({"type":"keyboard","id":4,"cancel":true}));
        assert_eq!(h.keys, vec![Press::B]);
        h.keyboard_request(json!({"type":"keyboard","id":5,"cancel":true}));
        assert!(h.keys.is_empty());
        h.gesture = Some(Instant::now());
        h.keyboard_request(request(6));
        assert!(h.editing());
        assert!(h.keys.is_empty());
    }
    #[test]
    fn cancelled_touch_cannot_activate_the_nearest_edge_button() {
        let (mut h, _events, mut input) = harness();
        h.pointer = Some(touch::Contact::new([42, 20], Rect::EVERYTHING));
        h.cancel_touch();
        h.cancel_touch();
        let Ok(Action::Page(v)) = input.try_recv() else { panic!() };
        assert_eq!(v["data"]["kind"], "cancel");
        assert!(h.gesture.is_none() && input.try_recv().is_err());
    }

    #[test]
    fn swipes_and_read_only_panels_cannot_open_the_keyboard() {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, PointerButton, RawInput};
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(0., 0.), vec2(400., 320.));
        let button = |y, pressed| Event::PointerButton {
            pos: pos2(100., y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for (read_only, end, granted) in [
            (false, 100., true),
            (false, 150., false),
            (true, 100., false),
            (true, 150., false),
        ] {
            let (mut h, _events, mut input) = harness();
            h.read_only = read_only;
            h.gesture = Some(Instant::now());
            let raw = RawInput {
                screen_rect: Some(rect),
                events: vec![button(100., true), button(end, false), Event::PointerGone],
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                h.point(
                    &DrawerRows {
                        ui,
                        theme: &Theme::default(),
                        focus: &mut Focus::default(),
                        clip: rect,
                        span: rect.x_range(),
                        y: 0.,
                        s: 1.,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    },
                    rect,
                );
            })
            .textures_delta
            .clear();
            assert_eq!(h.gesture.is_some(), granted);
            for kind in ["down", "up"] {
                let Ok(Action::Page(v)) = input.try_recv() else { panic!() };
                assert_eq!(v["data"]["kind"], kind);
            }
            assert!(input.try_recv().is_err());
        }
    }

    #[test]
    fn locale_only_refresh_is_deduplicated_and_retries_after_backpressure() {
        let (mut h, _events, mut input) = harness();
        h.sync_language("english");
        h.fixture = false;
        h.sync_language("schinese");
        assert!(input.try_recv().is_err());
        for _ in 0..8 {
            h.page("key", json!("back"));
        }
        h.sync_language("french");
        assert!(h.failure.is_none());
        assert_eq!(h.language, "schinese");
        for _ in 0..8 {
            assert!(input.try_recv().is_ok());
        }
        h.read_only = true;
        for name in ["french", "english", "schinese"] {
            h.sync_language(name);
            h.sync_language(name);
            let Ok(Action::Page(value)) = input.try_recv() else { panic!() };
            assert_eq!(value, json!({"action":"update","data":{"language":name}}));
            assert!(input.try_recv().is_err());
            assert!(h.read_only);
        }
    }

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
