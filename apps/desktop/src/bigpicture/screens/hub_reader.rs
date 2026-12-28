//! Read-only native Game Detail community reader.  The host owns the return
//! stack; this module owns only the current reader visit and its transitions.
use super::super::{input::Press, osk};
use super::{BigPicture, Frame, Page, Place};
use crate::builtin::hub::{self, HubTab, HubView, Io, ReaderUpdate, ReaderVisit, View};
use client::{Command, hub::Request};
use egui::{Id, Ui};
use i18n::t;
use model::AppId;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use ui::widgets as w;

pub(in crate::bigpicture) const ROUTE: &str = "bp-native-hub-reader";
static VISITS: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Hub,
    Guides,
    Discussions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Visit {
    app: AppId,
    target: Target,
    generation: u64,
    token: u64,
}

impl Visit {
    fn arg(self) -> String {
        let tab = match self.target {
            Target::Hub => "hub",
            Target::Guides => "guides",
            Target::Discussions => "discussions",
        };
        format!("{}/{tab}/{}/{}", self.app, self.generation, self.token)
    }

    fn parse(raw: &str) -> Option<Self> {
        let mut p = raw.split('/');
        let app = p.next()?.parse::<AppId>().ok().filter(|i| *i != 0)?;
        let target = match p.next()? {
            "hub" => Target::Hub,
            "guides" => Target::Guides,
            "discussions" => Target::Discussions,
            _ => return None,
        };
        let generation = p.next()?.parse().ok()?;
        let token = p.next()?.parse::<u64>().ok().filter(|i| *i != 0)?;
        p.next().is_none().then_some(Self {
            app,
            target,
            generation,
            token,
        })
    }

    fn initial(self) -> View {
        match self.target {
            Target::Hub => View::Hub {
                app: self.app,
                tab: HubTab::All,
            },
            Target::Guides => View::Guides(self.app),
            Target::Discussions => View::Forum {
                app: self.app,
                forum: String::new(),
            },
        }
    }

    fn key(self) -> ReaderVisit {
        ReaderVisit {
            app: self.app,
            generation: self.generation,
            token: self.token,
        }
    }

    fn active(self, bp: &BigPicture) -> bool {
        page_visit(bp) == Some(self)
    }

    fn allows(self, view: &View) -> bool {
        match view {
            View::Hub {
                app,
                tab: HubTab::All | HubTab::Guides | HubTab::Discussions,
            }
            | View::Guides(app)
            | View::Forum { app, .. } => *app == self.app,
            View::Thread(url) => {
                url.starts_with(&format!("https://steamcommunity.com/app/{}/", self.app))
            }
            View::Item(id) => *id != 0, // Opened only from a guide list; the renderer also rechecks the selected entry.
            _ => false,
        }
    }
}

pub(super) fn open(bp: &mut BigPicture, f: &mut Frame, id: AppId, target: Target) {
    if id == 0 || bp.page() != Page::Game(id) {
        return;
    }
    let generation = hub::native_reader_owner(&f.app.state).map_or(0, |(_, g)| g);
    let visit = Visit {
        app: id,
        target,
        generation,
        token: VISITS.fetch_add(1, Relaxed),
    };
    bp.open(Page::Embedded(ROUTE.into(), Some(visit.arg())), f.now);
}

struct Reader {
    visit: Visit,
    view: HubView,
    keyboard: Option<osk::OskState>,
    keyboard_input: Option<(u64, osk::OskInput)>,
    blocked_frame: Option<u64>,
    painted_frame: Option<u64>,
    requested_focus: Option<Id>,
}

fn page_visit(bp: &BigPicture) -> Option<Visit> {
    if let Page::Embedded(route, Some(arg)) = bp.page()
        && route == ROUTE
    {
        return Visit::parse(&arg);
    }
    None
}

fn restore_focus(bp: &mut BigPicture, target: Option<Id>) {
    bp.focus.current = target;
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
}

fn cancel_edge(presses: &[(Press, bool)], escape: bool) -> bool {
    escape || presses.iter().any(|&(press, _)| press == Press::B)
}

fn retain_after_back(presses: &mut Vec<(Press, bool)>, allow_root_back: bool) {
    let mut allow_root_back = allow_root_back;
    presses.retain(|&(press, _)| match press {
        Press::B => std::mem::take(&mut allow_root_back),
        Press::A
        | Press::Move(_)
        | Press::ToggleOsk
        | Press::X
        | Press::Y
        | Press::Lb
        | Press::Rb
        | Press::Lt
        | Press::Rt
        | Press::L3
        | Press::Scroll(_) => false,
        _ => true,
    });
}

/// Call before the host's global input dispatch, only while this page owns input.
/// Returns true when an uncaught root Back remains for the host stack.
pub(in crate::bigpicture) fn route_input(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    presses: &mut Vec<(Press, bool)>,
) -> bool {
    let Some(visit) = page_visit(bp) else {
        return false;
    };
    let reader = ctx.data(|d| d.get_temp::<Arc<Mutex<Reader>>>(Id::new(ROUTE)));
    let Some(reader) = reader else {
        let back = cancel_edge(presses, false);
        if back {
            retain_after_back(presses, true);
        }
        return back;
    };
    let Ok(mut reader) = reader.lock() else {
        return false;
    };
    if reader.visit != visit {
        return false;
    }
    let frame = ctx.cumulative_frame_nr();
    if reader.blocked_frame == Some(frame) {
        retain_after_back(presses, false);
        return false;
    }
    let escape = reader.view.reader_is_editing() && ctx.input(|i| i.events.iter().any(|e| {
        matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none())
    }));
    if cancel_edge(presses, escape) {
        let handled = if reader.keyboard.take().is_some() {
            reader.view.reader_search_refocus();
            true
        } else if let Some(anchor) = reader.view.reader_back() {
            reader.requested_focus = anchor;
            restore_focus(bp, anchor);
            true
        } else {
            false
        };
        reader.blocked_frame = Some(frame);
        reader.keyboard_input = None;
        retain_after_back(presses, !handled);
        ctx.request_repaint();
        return !handled;
    }

    if presses
        .iter()
        .any(|&(p, _)| matches!(p, Press::A | Press::Move(_)))
        || ctx.input(|i| i.pointer.any_pressed())
    {
        reader.requested_focus = None;
    }
    if reader.view.reader_is_editing()
        && reader.keyboard.is_none()
        && presses.iter().any(|&(press, _)| press == Press::ToggleOsk)
    {
        reader.keyboard = Some(osk::OskState::game_draft());
        reader.blocked_frame = Some(frame);
        retain_after_back(presses, false);
        ctx.request_repaint();
        return false;
    }
    if reader.keyboard.is_some() {
        let mut input = osk::OskInput::default();
        presses.retain(|&(press, from_keys)| match press {
            Press::A
            | Press::Move(_)
            | Press::ToggleOsk
            | Press::X
            | Press::Y
            | Press::Lb
            | Press::Rb
            | Press::Lt
            | Press::Rt
            | Press::L3 => {
                input.handle_press(press, from_keys);
                false
            }
            Press::Scroll(_) => false,
            _ => true,
        });
        reader.keyboard_input = Some((frame, input));
    }
    false
}

pub(super) fn draw(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, arg: Option<&str>) -> f32 {
    let Some(visit) = arg.and_then(Visit::parse) else {
        return f.view.height();
    };
    let slot = Id::new(ROUTE);
    let area = f.view.shrink2(egui::vec2(f.pad * 0.5, 6.0 * f.s));
    let ctx = ui.ctx().clone();
    ui.painter()
        .rect_filled(f.view, egui::CornerRadius::ZERO, f.t.bg);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((ROUTE, visit.token))
            .max_rect(area)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.set_clip_rect(area.intersect(ui.clip_rect()));
    let owner = hub::native_reader_owner(&f.app.state);
    if f.app.demo || owner.map(|(_, g)| g) != Some(visit.generation) {
        ctx.data_mut(|d| {
            d.remove::<Arc<Mutex<Reader>>>(slot);
        });
        child.add_space(14.0);
        child.label(w::text(
            t!("Sign in to Steam to read community content. Go back and reopen this page."),
            15.0,
            f.t.text_dim,
        ));
        return f.view.height();
    }
    let reader = ctx.data_mut(|d| {
        let prev = d.get_temp::<Arc<Mutex<Reader>>>(slot);
        if let Some(prev) = prev {
            if prev.lock().is_ok_and(|r| r.visit == visit) {
                return prev;
            }
        }
        let mut view = HubView::default();
        view.open(visit.initial(), true);
        let next = Arc::new(Mutex::new(Reader {
            visit,
            view,
            keyboard: None,
            keyboard_input: None,
            blocked_frame: None,
            painted_frame: None,
            requested_focus: None,
        }));
        d.insert_temp(slot, next.clone());
        next
    });
    let Ok(mut reader) = reader.lock() else {
        return f.view.height();
    };
    let frame = ctx.cumulative_frame_nr();
    let live = child.is_enabled()
        && visit.active(bp)
        && super::super::handoff::focused(&ctx)
        && ctx.current_pass_index() == 0
        && reader.blocked_frame != Some(frame)
        && reader.painted_frame != Some(frame);
    let body_input = live && reader.keyboard.is_none();
    if !body_input {
        child.disable();
    }
    // Focus::item also handles pointers. Snapshot the single A edge before a
    // pointer on another tile can change the focused ID during layout.
    let mut confirm = if body_input && !bp.focus.moved && bp.focus.take_press() {
        bp.focus.current
    } else {
        None
    };
    let desired = reader.requested_focus;
    let mut recovered = false;
    let (commands, choice) = {
        let mut focus = |row_ui: &Ui, response: &egui::Response| {
            if !response.enabled() || !row_ui.is_enabled() {
                return false;
            }
            let clip = row_ui.clip_rect();
            if desired == Some(response.id) && !recovered {
                restore_focus(bp, desired);
                recovered = true;
            }
            let hit = bp
                .focus
                .item(row_ui, response.id, response.rect, clip, Place::Page);
            if hit.focused && bp.focus.moved && !clip.contains_rect(response.rect) {
                response.scroll_to_me(Some(egui::Align::Center));
            }
            if confirm == Some(response.id) && clip.intersects(response.rect) {
                confirm.take();
                true
            } else {
                false
            }
        };
        let mut io = Io::new_reader(&f.app.state, visit.key(), &mut focus);
        reader.view.show(&mut child, &f.t, &mut io);
        io.finish_reader(visit.key())
    };
    if !live || !visit.active(bp) || hub::native_reader_owner(&f.app.state) != owner {
        reader.view.retire_reader_commands(&commands);
        return f.view.height();
    }
    reader.painted_frame = Some(frame);
    if recovered {
        reader.requested_focus = None;
    }

    let out = if let Some(mut keyboard) = reader.keyboard.take() {
        let input = reader
            .keyboard_input
            .take()
            .filter(|(f, _)| *f == frame)
            .map_or_else(osk::OskInput::default, |(_, input)| input);
        let mut out = ReaderUpdate::default();
        if let Some(draft) = reader.view.reader_search_draft() {
            let _ =
                osk::edit_physical_segment(&mut keyboard, draft, &ctx, false, false, false, false);
            let actions = osk::draw_overlay(
                &mut keyboard,
                ui,
                &f.t,
                f.s,
                ctx.content_rect(),
                f.now,
                &t!("Search"),
                input,
            );
            let mut dismissed = false;
            for action in actions {
                let effect =
                    osk::apply_overlay_action(&mut keyboard, draft, action, Some(256), false);
                if effect.hide {
                    dismissed = true;
                    reader.view.reader_search_refocus();
                    break;
                }
                if effect.submitted {
                    dismissed = true;
                    out = reader.view.reader_search_submit();
                    break;
                }
            }
            if !dismissed {
                reader.keyboard = Some(keyboard);
            } else {
                ctx.request_repaint();
            }
        }
        out
    } else {
        choice.map_or_else(ReaderUpdate::default, |choice| {
            reader
                .view
                .apply_reader_choice(visit.key(), choice, |view| visit.allows(view))
        })
    };
    if out.show_osk {
        reader.keyboard = Some(osk::OskState::game_draft());
        ctx.request_repaint();
    }
    if let Some(anchor) = out.focus {
        reader.requested_focus = anchor;
        restore_focus(bp, anchor);
        ctx.request_repaint();
    }
    if out.retire_requests {
        reader.view.retire_reader_commands(&commands);
        ctx.request_repaint();
    } else {
        for cmd in commands {
            if let Command::Hub(Request::Reader(ticket)) = cmd {
                if ticket.app == visit.app
                    && ticket.login_generation == visit.generation
                    && owner == Some((ticket.owner, ticket.login_generation))
                {
                    f.app.client.send(Command::Hub(Request::Reader(ticket)));
                }
            }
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
        let v = Visit {
            app: 42,
            target: Target::Guides,
            generation: 5,
            token: 7,
        };
        bp.open(Page::Embedded(ROUTE.into(), Some(v.arg())), 0.2);
        bp.back(0.3);
        assert_eq!(bp.page(), Page::Game(42));
        assert_eq!(bp.focus.current, Some(source));
    }

    #[test]
    fn w16_reader_back_retires_same_frame_confirm_and_duplicate_back() {
        use super::super::super::focus::Dir;
        for root in [false, true] {
            let mut presses = vec![
                (Press::A, false),
                (Press::B, false),
                (Press::Move(Dir::Down), false),
                (Press::B, false),
                (Press::A, false),
                (Press::QuickAccess, false),
            ];
            assert!(cancel_edge(&presses, false));
            retain_after_back(&mut presses, root);
            assert_eq!(
                presses,
                if root {
                    vec![(Press::B, false), (Press::QuickAccess, false)]
                } else {
                    vec![(Press::QuickAccess, false)]
                }
            );
        }
    }

    #[test]
    fn w14_reader_root_preserves_app_and_target_and_never_admits_external_routes() {
        for target in [Target::Hub, Target::Guides, Target::Discussions] {
            let v = Visit {
                app: 42,
                target,
                generation: 5,
                token: 7,
            };
            assert_eq!(Visit::parse(&v.arg()), Some(v));
            assert!(v.allows(&v.initial()));
            assert!(!v.allows(&View::Forum {
                app: 43,
                forum: String::new()
            }));
            assert!(!v.allows(&View::Page("store".into(), None)));
            assert!(!v.allows(&View::Thread(
                "https://steamcommunity.com/app/420/discussions/0/1/".into()
            )));
        }
        assert!(Visit::parse("0/guides/5/7").is_none());
        assert!(Visit::parse("42/guides/5/7/extra").is_none());
    }
}
