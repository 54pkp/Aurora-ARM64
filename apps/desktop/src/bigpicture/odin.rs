//! Drive game-mode drawers from App::logic, independently of the launcher's
//! background UI. The Wayland/EGL worker owns neither Steam state nor inputs
//! outside the short-lived layer. An SDL background event alone never grants
//! us ownership of the buttons that still belong to the game.
use super::{BigPicture, Device, Frame, Page, PictureSurface, Playback, Press, SteamApp, Tab, input, menu, quick_access};
use crate::odin_layer::{self, Host, Message};
use egui::{Context, Pos2, Rect, Vec2, ViewportId};
use extensions::Action;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
mod bridge;
pub(crate) use bridge::guard;
mod damage;
mod gate;
mod game_keyboard;
use crate::odin_sway::text_target::Owner;
pub(crate) mod language_probe;
mod pinyin_probe;
mod plumber;

#[derive(Default)]
pub(super) struct GameMenu {
    test: Option<mpsc::Receiver<ProbeEvent>>,
    enabled: bool,
    game: Playback,
    controller: Option<bridge::Bridge>,
    drawer: Option<Drawer>,
}

impl GameMenu {
    pub(super) fn new(ctx: &Context) -> Self {
        Self {
            test: probe_keys(ctx),
            enabled: bridge::enabled(),
            ..Default::default()
        }
    }
}

enum ProbeEvent {
    Key(Press),
    PluginFixture(&'static str),
    PanelInfo,
    Language(bool),
    Pinyin,
    Text(bool),
    Preview(&'static str),
}

// A small, one-way test port inside the disposable demo namespace only.
// Only Home, allowlisted previews and the ephemeral language fixture can be activated.
// No general confirm, text, account access, network, or system bus.
fn probe_keys(ctx: &Context) -> Option<mpsc::Receiver<ProbeEvent>> {
    use std::{env, os::unix::net::UnixDatagram, path::Path};
    if !["AURORA_ISOLATED_PROBE", "AURORA_WAYLAND_PROBE", "AURORA_MENU_PROBE"]
        .iter()
        .all(|k| env::var(k).as_deref() == Ok("1"))
        || env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/tmp/run")
        || !["--demo", "--no-local", "--no-auto-login", "--separate"]
            .iter()
            .all(|k| env::args().any(|v| v == *k))
        || Path::new("/dev/input").exists()
        || Path::new("/run/dbus/system_bus_socket").exists()
    {
        return None;
    }
    let text = env::var("AURORA_TEXT_FIXTURE").as_deref() == Ok("1")
        && env::var("HOME").as_deref() == Ok("/tmp/home") && !Path::new("/dev/dri/card1").exists();
    let pinyin = env::var("AURORA_PINYIN_FIXTURE").as_deref() == Ok("1")
        && env::var("HOME").as_deref() == Ok("/tmp/home") && !Path::new("/dev/dri/card1").exists();
    let language = language_probe::enabled();
    let fixture = env::var("AURORA_LSFG_FIXTURE").as_deref() == Ok("1") && env::var("HOME").as_deref() == Ok("/tmp/home");
    let power = env::var("AURORA_POWER_FIXTURE").as_deref() == Ok("1")
        && env::var("HOME").as_deref() == Ok("/tmp/home") && !Path::new("/dev/dri/card1").exists();
    let panel = env::var("AURORA_COLOR_FIXTURE").as_deref() == Ok("1")
        && !Path::new("/dev/dri/card1").exists() && Path::new("/app/color.json").is_file();
    let socket = UnixDatagram::bind("/tmp/run/aurora-menu-probe").ok()?;
    let (send, recv) = mpsc::sync_channel(8);
    let main = odin_layer::Wake::new(ctx);
    std::thread::Builder::new()
        .name("menu-test".into())
        .spawn(move || {
            let mut buf = [0; 16];
            while let Ok(len) = socket.recv(&mut buf) {
                let key = if fixture && matches!(&buf[..len], b"edit" | b"adjust" | b"review" | b"turnip" | b"sysmem") {
                    ProbeEvent::Preview(match &buf[..len] {
                        b"edit" => "edit",
                        b"adjust" => "adjust",
                        b"turnip" => "turnip",
                        b"sysmem" => "sysmem",
                        _ => "review",
                    })
                } else if text && &buf[..len] == b"text" {
                    ProbeEvent::Key(Press::ToggleOsk)
                } else if text && matches!(&buf[..len], b"compose" | b"insert") {
                    ProbeEvent::Text(&buf[..len] == b"insert")
                } else if pinyin && &buf[..len] == b"ime" {
                    ProbeEvent::Pinyin
                } else if language && matches!(&buf[..len],b"lang" | b"lang-up") {
                    ProbeEvent::Language(&buf[..len] == b"lang-up")
                } else if panel && &buf[..len] == b"panel" {
                    ProbeEvent::PanelInfo
                } else if fixture && &buf[..len] == b"lsfg" {
                    ProbeEvent::PluginFixture("LSFG-VK + SGSR")
                } else if power && &buf[..len] == b"armada" {
                    ProbeEvent::PluginFixture("Armada Control")
                } else if power && matches!(&buf[..len], b"power" | b"high" | b"eco") {
                    ProbeEvent::Preview(match &buf[..len] {
                        b"high" => "high",
                        b"eco" => "eco",
                        _ => "power",
                    })
                } else {
                    ProbeEvent::Key(match &buf[..len] {
                        b"guide" => Press::Guide,
                        b"home" => Press::A,
                        b"quick" => Press::QuickAccess,
                        b"back" => Press::B,
                        b"next" => Press::Rb,
                        b"prev" => Press::Lb,
                        _ => continue,
                    })
                };
                if send.send(key).is_err() {
                    break;
                }
                main.request();
            }
        })
        .ok()?;
    Some(recv)
}

struct Drawer {
    host: Host,
    ctx: Context,
    size: Option<[u32; 2]>,
    slot: bool,
    submitted: bool,
    mapped: bool,
    closing: bool,
    dirty: bool,
    next: Arc<Mutex<Option<Instant>>>,
    events: Vec<egui::Event>,
    keys: Vec<Press>,
    sheet: Box<BigPicture>,
    plugin_fixture: Option<&'static str>,
    ime: pinyin_probe::Trial,
    editor: Option<game_keyboard::Editor>,
    started: Instant,
    last_label: Option<&'static str>,
    damage: damage::Damage,
}

impl Drawer {
    fn open(main: &Context, app: &SteamApp, press: Press, keyboard: Option<Owner>) -> std::io::Result<Self> {
        let started = Instant::now();
        let host = Host::open(main.clone(), keyboard)?;
        let ctx = Context::default();
        let t = &app.prefs.theme;
        egui_extras::install_image_loaders(&ctx);
        ui::install_fonts_for_theme(&ctx, false, t.weight_preset, None);
        crate::image_cache::ImageCache::install(&ctx, app._rt.handle().clone());
        t.apply(&ctx);
        let next: Arc<Mutex<Option<Instant>>> = Arc::default();
        let (wake, target) = (Arc::clone(&next), main.clone());
        ctx.set_request_repaint_callback(move |request| {
            let Some(at) = Instant::now().checked_add(request.delay) else {
                return;
            };
            if let Ok(mut pending) = wake.lock()
                && pending.is_none_or(|old| at < old)
            {
                *pending = Some(at);
                drop(pending);
                target.request_repaint_after_for(request.delay, ViewportId::ROOT);
            }
        });
        Ok(Self {
            host,
            ctx,
            size: None,
            slot: false,
            submitted: false,
            mapped: false,
            closing: false,
            dirty: true,
            next,
            events: vec![],
            keys: if keyboard.is_some() { vec![] } else { vec![press] },
            editor: keyboard.map(|_| game_keyboard::Editor::new()),
            sheet: Box::new(BigPicture::game_drawer()),
            plugin_fixture: None,
            ime: Default::default(),
            started,
            last_label: None,
            damage: damage::Damage::default(),
        })
    }

    fn receive(&mut self, main: &Context, app: &mut SteamApp) -> bool {
        loop {
            match self.host.events.try_recv() {
                Ok(Message::Closed) | Err(mpsc::TryRecvError::Disconnected) => return false,
                Err(mpsc::TryRecvError::Empty) => return true,
                Ok(Message::Configure(size)) => {
                    self.size = Some(size);
                    self.damage = damage::Damage::default();
                    self.dirty = true;
                }
                Ok(Message::Ready) => {
                    self.slot = true;
                    self.mapped |= self.submitted;
                }
                Ok(Message::NotInserted) => {
                    app.toast(
                        main.input(|i| i.time),
                        i18n::t!("Game keyboard"),
                        i18n::t!("No text was inserted. Check the active field and try again."),
                    );
                }
                Ok(Message::Text(status)) => {
                    if let Some(editor) = &mut self.editor {
                        editor.change(status);
                        self.dirty = true;
                    }
                }
                Ok(Message::Input(e)) => {
                    self.events.push(e);
                    self.dirty = true;
                }
            }
        }
    }

    fn draw(
        &mut self,
        main: &Context,
        root: &mut BigPicture,
        app: &mut SteamApp,
        actions: &mut Vec<Action>,
        probe: bool,
    ) -> bool {
        if !self.receive(main, app) {
            return false;
        }
        if self.closing {
            return true;
        }
        let Some([w, h]) = self.size else { return true };
        if !self.slot {
            return true;
        }
        if let Ok(mut next) = self.next.lock() {
            if next.is_some_and(|deadline| deadline <= Instant::now()) {
                self.dirty = true;
            }
            if !self.dirty {
                if let Some(at) = *next {
                    main.request_repaint_after_for(at.saturating_duration_since(Instant::now()), ViewportId::ROOT);
                }
                return true;
            }
            *next = None;
        }
        self.dirty = false;
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32));
        let now = self.started.elapsed().as_secs_f64();
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(now),
            focused: true,
            events: std::mem::take(&mut self.events),
            max_texture_side: Some(8192),
            ..Default::default()
        };
        let vp = raw.viewports.entry(ViewportId::ROOT).or_default();
        vp.native_pixels_per_point = Some(1.0);
        vp.monitor_size = Some(screen.size());
        vp.focused = Some(true);
        // The root can keep receiving compositor frames while a layer is up.
        // Share the control worker but never share page stacks or egui ids.
        let bp = &mut *self.sheet;
        std::mem::swap(&mut bp.system, &mut root.system);
        bp.pads = root.pads;
        bp.playback = if probe && self.plugin_fixture == Some("LSFG-VK + SGSR") {
            Playback::Steam(999901)
        } else {
            root.playback
        };
        if probe && self.keys.is_empty() && self.events.is_empty() && let Some(key) = self.ime.before_frame(bp) {
            self.keys.push(key);
        }
        let mut transitioned = false;
        let mut out = self.ctx.run_ui(raw, |ui| {
            transitioned = false;
            if let Some(editor) = &mut self.editor {
                let s = bp.compute_scale(ui.ctx(), screen, app.prefs.bigpicture_scale);
                editor.frame(ui, screen, s, &app.prefs.theme, now, &mut self.keys);
                return;
            }
            if bp.surface == PictureSurface::Pages {
                bp.queued.append(&mut self.keys);
                bp.frame(app, ui, actions);
                return;
            }
            let mut presses: Vec<_> = input::keyboard(ui.ctx(), false).into_iter().map(|p| (p, true)).collect();
            presses.extend(self.keys.drain(..).map(|p| (p, false)));
            if let Some((_, from_keyboard)) = presses.last() {
                bp.device = if *from_keyboard { Device::Keyboard } else { Device::Pad };
            }
            for (press, keyboard) in presses {
                let opened = if bp.menu.is_none() && bp.quick_access.is_none() {
                    0.0
                } else {
                    now
                };
                match press {
                    Press::Guide | Press::Start if bp.menu.is_none() => bp.open_menu(opened),
                    Press::QuickAccess if bp.quick_access.is_none() => {
                        bp.open_quick_access(ui.ctx(), quick_access::Section::System, opened)
                    }
                    _ if bp.menu.is_some() => {
                        // Guide toggles this in-game layer. Never exit Big
                        // Picture or switch sessions from a repeated Guide.
                        let key = if press == Press::Guide { Press::B } else { press };
                        if let Some(m) = &mut bp.menu {
                            m.input(&[(key, keyboard)], now);
                        }
                    }
                    _ => {
                        if let Some(qa) = &mut bp.quick_access {
                            qa.input(&[(press, keyboard)], now);
                        }
                    }
                }
            }
            bp.sys_status = bp.system.snapshot(bp.quick_access.is_some(), Some(ui.ctx()));
            let s = bp.compute_scale(ui.ctx(), screen, app.prefs.bigpicture_scale);
            let t = app.prefs.theme.clone();
            let mut frame = Frame {
                app,
                actions,
                t,
                s,
                view: screen,
                pad: 40.0 * s,
                now,
                x: false,
                y: false,
                lt: false,
                rt: false,
                stick_scroll: 0.0,
            };
            if bp.menu.is_some() {
                menu::show(bp, ui, &mut frame, screen);
            }
            if bp.quick_access.is_some() {
                quick_access::show(bp, ui, &mut frame, screen);
            }
            if bp.surface == PictureSurface::Pages {
                // A drawer opened a tab, chat, settings or another page.
                // Repaint that page on this layer, even with the launcher
                // fully occluded. Do not present it as a new popup.
                transitioned = true;
                bp.menu = None;
                bp.quick_access = None;
                ui.ctx().request_repaint();
            }
        });
        std::mem::swap(&mut bp.system, &mut root.system);
        let label = if let Some(editor) = &self.editor {
            editor.label()
        } else if !bp.active {
            None
        } else if bp.menu.is_some() {
            Some("guide")
        } else if let Some(drawer) = &bp.quick_access {
            Some(match drawer.section {
                quick_access::Section::System => "system",
                quick_access::Section::Performance if probe => drawer.color_label(),
                quick_access::Section::Performance => "performance",
                quick_access::Section::Notifications => "notifications",
                quick_access::Section::Friends => "friends",
                quick_access::Section::Decky if probe => drawer.decky_label(),
                quick_access::Section::Decky => "decky",
            })
        } else if bp.surface == PictureSurface::Pages {
            Some(match bp.page() {
                Page::Tab(Tab::Home) => "home",
                Page::Tab(Tab::Library) if probe => self.ime.after_frame(bp),
                Page::Tab(Tab::Library) => "library",
                Page::Tab(Tab::Friends) => "people",
                Page::Tab(Tab::Downloads) => "downloads",
                Page::Tab(Tab::Store) => "store",
                Page::Settings => "settings",
                Page::GameManage(language_probe::APP) | Page::GameLanguage(language_probe::APP) if probe => language_probe::label(bp,app,actions),
                _ => "page",
            })
        } else {
            None
        };
        if probe && self.ime.running() {
            self.dirty = true;
            self.ctx.request_repaint();
        }
        if probe && !transitioned && self.last_label != label {
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: the pointer refers to writable timespec storage.
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 {
                eprintln!(
                    "aurora-layer-ui: {} {}",
                    label.unwrap_or("closed"),
                    i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec)
                );
            }
            eprintln!("aurora-layer-probe: {}", label.unwrap_or("closed"));
        }
        if !transitioned {
            self.last_label = label;
        }
        if label.is_none() {
            self.closing = true;
            if let Some(text) = self.editor.as_mut().and_then(game_keyboard::Editor::take_submission)
                && self.host.commit_text(text)
            {
                return true;
            }
            self.host.close();
            return true;
        }
        if let Some(vp) = out.viewport_output.get(&ViewportId::ROOT)
            && vp.repaint_delay < Duration::from_secs(3600)
            && let Some(at) = Instant::now().checked_add(vp.repaint_delay)
            && let Ok(mut pending) = self.next.lock()
            && pending.is_none_or(|v| at < v)
        {
            *pending = Some(at);
            main.request_repaint_after_for(vp.repaint_delay, ViewportId::ROOT);
        }
        let ppp = out.pixels_per_point;
        let primitives = self.ctx.tessellate(std::mem::take(&mut out.shapes), ppp);
        // Skip the completely transparent bootstrap frame when the opening
        // animation has not reached the visible part of the screen yet.
        let probe_label = if probe
            && !transitioned
            && primitives.iter().any(|item| match &item.primitive {
                egui::epaint::Primitive::Mesh(m) => m.vertices.iter().any(|v| {
                    v.color.a() > 220
                        && v.pos.x >= 0.0
                        && v.pos.x < screen.width()
                        && v.pos.y >= 0.0
                        && v.pos.y < screen.height()
                        && item.clip_rect.contains(v.pos)
                }),
                _ => false,
            }) {
            label
        } else {
            None
        };
        // Reuse the existing frame callback slot if we don't commit. A new
        // callback is only scheduled by the layer worker on submission.
        let idle = out.viewport_output.get(&ViewportId::ROOT)
            .is_none_or(|vp| vp.repaint_delay >= Duration::from_millis(40));
        let scene = self.damage.prepare(primitives, ppp, &out.textures_delta, probe_label, idle);
        if probe && idle {
            let causes = self.ctx.repaint_causes();
            let cause = causes.first().map(|c| (c.file.rsplit('/').next().unwrap_or("?"), c.line));
            eprintln!("aurora-layer-idle: {} {cause:?}", if scene.is_some() {"submit"} else {"unchanged"});
        }
        let Some(primitives) = scene else {
            return true;
        };
        self.slot = false;
        self.submitted = true;
        if !self.host.submit(odin_layer::Frame {
            primitives,
            probe_label,
            ppp,
            textures: out.textures_delta,
        }) {
            self.closing = true;
            self.host.close();
        }
        true
    }
}

pub(crate) fn logic(app: &mut SteamApp, main: &Context) {
    let playing = app.bigpicture.playback;
    let active = app.bigpicture.active && !app.demo && !app.exiting;
    let state = &mut app.bigpicture.odin;
    let probe = state.test.is_some() && app.demo;
    let target = if state.enabled && active { playing } else { Playback::Idle };
    let mut failed = false;
    if state.game != target {
        // The input guard owns the entire play session, not an individual
        // app id. Keep it alive during a hand-off so two profile restores
        // cannot race. Discard a stale drawer before showing another title.
        if let Some(drawer) = &mut state.drawer {
            drawer.closing = true;
            drawer.host.close();
        }
        state.game = target;
        if target == Playback::Idle {
            if state.drawer.is_none() {
                state.controller = None;
            }
        } else if state.controller.is_none() {
            match bridge::Bridge::start(main) {
                Ok(bridge) => state.controller = Some(bridge),
                Err(e) => {
                    eprintln!("aurora-menu-input: {e}");
                    failed = true;
                }
            }
        }
    }
    if !probe && state.controller.is_none() && state.drawer.is_none() && !failed {
        return;
    }
    let mut buttons = vec![];
    if probe && let Some(keys) = &state.test {
        for event in keys.try_iter() {
            match event {
                ProbeEvent::Key(key) => buttons.push(key),
                ProbeEvent::Preview(action) => {
                    if let Some(drawer) = &mut state.drawer
                        && !drawer.closing
                        && drawer.plugin_fixture.is_some()
                        && drawer.keys.is_empty()
                        && drawer.sheet.quick_access.as_mut().is_some_and(|q| q.preview_action(action))
                    {
                        drawer.dirty = true;
                    }
                }
                ProbeEvent::Text(finish) => {
                    if let Some(drawer) = &mut state.drawer
                        && !drawer.closing
                        && let Some(editor) = &mut drawer.editor
                    {
                        editor.preview(finish);
                        drawer.dirty = true;
                    }
                }
                ProbeEvent::Pinyin => {
                    if let Some(drawer) = &mut state.drawer {
                        pinyin_probe::Trial::start(drawer);
                    }
                }
                ProbeEvent::Language(up) => {
                    if let Some(drawer) = &mut state.drawer {
                        if up { language_probe::previous(drawer); } else { language_probe::advance(drawer); }
                    }
                }
                ProbeEvent::PanelInfo => {
                    if let Some(drawer) = &mut state.drawer
                        && drawer.last_label == Some("performance")
                        && !drawer.closing && drawer.keys.is_empty()
                        && drawer.sheet.quick_access.as_mut().is_some_and(quick_access::QuickAccess::preview_panel)
                    {
                        drawer.dirty = true;
                    }
                }
                ProbeEvent::PluginFixture(name) => {
                    if let Some(drawer) = &mut state.drawer
                        && drawer.last_label == Some("decky")
                        && drawer
                            .sheet
                            .quick_access
                            .as_mut()
                            .is_some_and(|q| q.open_demo_plugin(name))
                    {
                        drawer.plugin_fixture = Some(name);
                        drawer.dirty = true;
                    }
                }
            }
        }
    }
    if let Some(bridge) = &mut state.controller {
        loop {
            let press = match bridge.events.try_recv() {
                Ok(bridge::Event::Press(press)) => press,
                Err(mpsc::TryRecvError::Empty) => break,
                Ok(bridge::Event::Ended) | Err(mpsc::TryRecvError::Disconnected) => {
                    failed = true;
                    break;
                }
            };
            let mapped = match (app.prefs.bigpicture_swap_ab, press) {
                (true, Press::A) => Press::B,
                (true, Press::B) => Press::A,
                _ => press,
            };
            buttons.push(mapped);
        }
        if !buttons.is_empty() {
            bridge.notify(plumber::ACK);
        }
    }
    if failed {
        state.drawer = None;
        state.controller = None;
        app.toast(
            main.input(|i| i.time),
            i18n::t!("Controller"),
            i18n::t!("The in-game controller menu is unavailable. Check InputPlumber and its active profile."),
        );
        return;
    }
    if buttons.is_empty() && state.drawer.is_none() {
        return;
    }
    let mut bp = std::mem::take(&mut app.bigpicture);
    let mut layer = std::mem::take(&mut bp.odin);
    let mut actions = vec![];
    for key in buttons {
        if let Some(drawer) = &mut layer.drawer {
            if probe
                && key == Press::A
                && (!drawer.keys.is_empty()
                    || drawer.last_label != Some("guide")
                    || !drawer.sheet.menu.as_ref().is_some_and(menu::Menu::on_home))
            {
                continue;
            }
            if !drawer.closing {
                drawer.keys.push(key);
                drawer.dirty = true;
            }
        } else if (probe || target != Playback::Idle) && matches!(key, Press::Guide | Press::QuickAccess | Press::ToggleOsk) {
            let keyboard = if key == Press::ToggleOsk {
                if probe {
                    Some(Owner::Demo)
                } else if let Some(id) = target.profile()
                    && std::env::var("AURORA_GAME_KEYBOARD").as_deref() != Ok("0")
                {
                    Some(Owner::Game(id))
                } else {
                    if let Some(bridge) = &mut layer.controller {
                        bridge.notify(plumber::CLOSED);
                    }
                    continue;
                }
            } else {
                None
            };
            match Drawer::open(main, app, key, keyboard) {
                Ok(drawer) => layer.drawer = Some(drawer),
                Err(e) => {
                    eprintln!("aurora-layer: failed to start: {e}");
                    if let Some(bridge) = &mut layer.controller {
                        bridge.notify(plumber::CLOSED);
                    }
                }
            }
        }
    }
    if let Some(drawer) = &mut layer.drawer {
        let was_mapped = drawer.mapped;
        if !drawer.draw(main, &mut bp, app, &mut actions, probe) {
            layer.drawer = None;
            if let Some(bridge) = &mut layer.controller {
                bridge.notify(plumber::CLOSED);
            }
        } else if !was_mapped
            && drawer.mapped
            && !drawer.closing
            && let Some(bridge) = &mut layer.controller
        {
            bridge.notify(plumber::MAPPED);
        }
    }
    if target == Playback::Idle && layer.drawer.is_none() {
        layer.controller = None;
    }
    bp.odin = layer;
    app.bigpicture = bp;
    if !actions.is_empty() {
        app.apply_actions(main, actions);
    }
}
