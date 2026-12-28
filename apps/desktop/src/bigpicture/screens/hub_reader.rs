//! Read-only native Game Detail community reader.  The host owns the return
//! stack; this module owns only the current reader visit and its transitions.
use super::{BigPicture, Frame, Page, Place};
use crate::builtin::hub::{self, HubTab, HubView, Io, View};
use client::{Command, hub::Request};
use egui::{Id, Ui};
use i18n::t;
use model::AppId;
use std::sync::{Arc, Mutex, atomic::{AtomicU64, Ordering::Relaxed}};
use ui::widgets as w;

pub(in crate::bigpicture) const ROUTE: &str = "bp-native-hub-reader";
static VISITS: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target { Hub, Guides, Discussions }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Visit {
    app: AppId,
    target: Target,
    generation: u64,
    token: u64,
}

impl Visit {
    fn arg(self) -> String {
        let tab = match self.target { Target::Hub => "hub", Target::Guides => "guides", Target::Discussions => "discussions" };
        format!("{}/{tab}/{}/{}", self.app, self.generation, self.token)
    }

    fn parse(raw: &str) -> Option<Self> {
        let mut p = raw.split('/');
        let app = p.next()?.parse::<AppId>().ok().filter(|i| *i != 0)?;
        let target = match p.next()? { "hub" => Target::Hub, "guides" => Target::Guides, "discussions" => Target::Discussions, _ => return None };
        let generation = p.next()?.parse().ok()?;
        let token = p.next()?.parse::<u64>().ok().filter(|i| *i != 0)?;
        p.next().is_none().then_some(Self { app, target, generation, token })
    }

    fn initial(self) -> View {
        match self.target {
            Target::Hub => View::Hub { app: self.app, tab: HubTab::All },
            Target::Guides => View::Guides(self.app),
            Target::Discussions => View::Forum { app: self.app, forum: String::new() },
        }
    }

    fn allows(self, view: &View) -> bool {
        match view {
            View::Hub { app, tab: HubTab::All | HubTab::Guides | HubTab::Discussions }
            | View::Guides(app) | View::Forum { app, .. } => *app == self.app,
            View::Thread(url) => url.starts_with(&format!("https://steamcommunity.com/app/{}/", self.app)),
            View::Item(id) => *id != 0, // Opened only from a guide list; the renderer also rechecks the selected entry.
            _ => false,
        }
    }
}

pub(super) fn open(bp: &mut BigPicture, f: &mut Frame, id: AppId, target: Target) {
    if id == 0 || bp.page() != Page::Game(id) { return; }
    let generation = hub::native_reader_owner(&f.app.state).map_or(0, |(_, g)| g);
    let visit = Visit { app: id, target, generation, token: VISITS.fetch_add(1, Relaxed) };
    bp.open(Page::Embedded(ROUTE.into(), Some(visit.arg())), f.now);
}

struct Reader {
    visit: Visit,
    view: HubView,
}

pub(super) fn draw(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, arg: Option<&str>) -> f32 {
    let Some(visit) = arg.and_then(Visit::parse) else { return f.view.height() };
    let slot = Id::new(ROUTE);
    let area = f.view.shrink2(egui::vec2(f.pad * 0.5, 6.0 * f.s));
    ui.painter().rect_filled(f.view, egui::CornerRadius::ZERO, f.t.bg);
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt((ROUTE, visit.token)).max_rect(area)
        .layout(egui::Layout::top_down(egui::Align::Min)));
    child.set_clip_rect(area.intersect(ui.clip_rect()));
    if f.app.demo || hub::native_reader_owner(&f.app.state).map(|(_, g)| g) != Some(visit.generation) {
        ui.ctx().data_mut(|d| { d.remove::<Arc<Mutex<Reader>>>(slot); });
        child.add_space(14.0);
        child.label(w::text(t!("Sign in to Steam to read community content. Go back and reopen this page."), 15.0, f.t.text_dim));
        return f.view.height();
    }
    let reader = ui.ctx().data_mut(|d| {
        let prev = d.get_temp::<Arc<Mutex<Reader>>>(slot);
        if let Some(prev) = prev {
            if prev.lock().is_ok_and(|r| r.visit == visit) { return prev; }
        }
        let mut view = HubView::default();
        view.open(visit.initial(), true);
        let next = Arc::new(Mutex::new(Reader { visit, view }));
        d.insert_temp(slot, next.clone());
        next
    });
    let Ok(mut reader) = reader.lock() else { return f.view.height() };
    let (commands, navigate) = {
        let mut focus = |row_ui: &Ui, response: &egui::Response| {
            if !response.enabled() || !row_ui.is_enabled() { return false; }
            let hit = bp.focus.item(row_ui, response.id, response.rect, row_ui.clip_rect(), Place::Page);
            if hit.focused && bp.focus.moved && !row_ui.clip_rect().contains_rect(response.rect) {
                response.scroll_to_me(Some(egui::Align::Center));
            }
            hit.activated && !bp.focus.moved && row_ui.clip_rect().intersects(response.rect)
        };
        let mut io = Io::new_reader(&f.app.state, visit.app, &mut focus);
        reader.view.show(&mut child, &f.t, &mut io);
        (io.cmds, io.open.into_iter().find(|v| visit.allows(v)))
    };
    if child.is_enabled() {
        for cmd in commands {
            if let Command::Hub(Request::Reader(ticket)) = cmd {
                if ticket.app == visit.app && ticket.login_generation == visit.generation
                    && hub::native_reader_owner(&f.app.state) == Some((ticket.owner, ticket.login_generation))
                {
                    f.app.client.send(Command::Hub(Request::Reader(ticket)));
                }
            }
        }
        if let Some(navigate) = navigate {
            // Internal views replace the reader view, not the game card underneath it.
            reader.view.open(navigate, true);
            bp.focus.current = None;
            child.ctx().request_repaint();
        }
    }
    f.view.height()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w14_reader_host_back_restores_exact_game_card_focus() {
        let mut bp = BigPicture::default();
        bp.open(Page::Game(42), 0.1);
        let source = Id::new("synthetic-detail-card");
        bp.focus.current = Some(source);
        let v = Visit { app: 42, target: Target::Guides, generation: 5, token: 7 };
        bp.open(Page::Embedded(ROUTE.into(), Some(v.arg())), 0.2);
        bp.back(0.3);
        assert_eq!(bp.page(), Page::Game(42));
        assert_eq!(bp.focus.current, Some(source));
    }

    #[test]
    fn w14_reader_root_preserves_app_and_target_and_never_admits_external_routes() {
        for target in [Target::Hub, Target::Guides, Target::Discussions] {
            let v = Visit { app: 42, target, generation: 5, token: 7 };
            assert_eq!(Visit::parse(&v.arg()), Some(v));
            assert!(v.allows(&v.initial()));
            assert!(!v.allows(&View::Forum { app: 43, forum: String::new() }));
            assert!(!v.allows(&View::Page("store".into(), None)));
            assert!(!v.allows(&View::Thread("https://steamcommunity.com/app/420/discussions/0/1/".into())));
        }
        assert!(Visit::parse("0/guides/5/7").is_none());
        assert!(Visit::parse("42/guides/5/7/extra").is_none());
    }
}
