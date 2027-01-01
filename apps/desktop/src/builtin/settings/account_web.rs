//! Only fixed public URLs leave settings. Never carry session or profile data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Site {
    Funds,
    Email,
    Faq,
    Guard,
    Devices,
    Password,
    Phone,
    Family,
}
impl Site {
    fn url(self) -> &'static str {
        match self {
            Self::Funds => "https://store.steampowered.com/steamaccount/addfunds",
            Self::Email => "https://help.steampowered.com/wizard/HelpChangeEmail",
            Self::Faq => "https://help.steampowered.com/faqs/view/647C-5CC1-7EA9-3C29",
            Self::Guard => "https://store.steampowered.com/twofactor/manage",
            Self::Devices => "https://store.steampowered.com/account/authorizeddevices",
            Self::Password => "https://help.steampowered.com/wizard/HelpChangePassword",
            Self::Phone => "https://store.steampowered.com/phone/manage",
            Self::Family => "https://store.steampowered.com/account/familymanagement",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct AccountVisit {
    owner: u64,
    epoch: u64,
    connection: Option<u64>,
}

impl AccountVisit {
    fn valid(self) -> bool {
        self.owner != 0 && self.epoch != 0 && self.connection != Some(0)
    }
}

#[derive(Clone, Copy)]
struct Prompt {
    site: Site,
    visit: AccountVisit,
    first: u64,
    last: u64,
    online: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Surface {
    #[default]
    Desktop,
    Family(u64),
    Covered,
}

#[derive(Default)]
pub(crate) struct Handoff {
    surface: Surface,
    origin: Option<egui::Id>,
    restore: Option<egui::Id>,
    #[cfg(test)]
    capture: Option<Vec<Intent>>, // offline fixture: never dispatch a real external action
    pending: Option<Prompt>,
}

#[derive(Debug, PartialEq)]
enum Intent {
    Open(Site),
    Copy(Site),
}

impl Handoff {
    pub(crate) fn clear(&mut self) {
        self.pending = None;
        self.origin = None;
        self.restore = None;
    }

    pub(crate) fn bind_surface(&mut self, next: Surface) {
        if self.surface != next || next == Surface::Covered { self.clear(); }
        self.surface = next;
    }

    fn restore_origin(&mut self, trigger: &egui::Response) {
        if self.restore == Some(trigger.id) {
            self.restore = None;
            trigger.request_focus();
        }
    }

    fn begin(&mut self, site: Site, visit: Option<AccountVisit>, frame: u64, online: bool) {
        if self.surface == Surface::Covered { return; }
        if let Some(visit) = visit.filter(|visit| visit.valid() && self.pending.is_none()) {
            self.pending = Some(Prompt {
                site,
                visit,
                first: frame,
                last: frame,
                online,
            });
        }
    }
    fn current(&mut self, visit: Option<AccountVisit>, frame: u64, online: bool) -> Option<Prompt> {
        let mut p = self.pending.take()?;
        if visit != Some(p.visit) || online != p.online || frame.checked_sub(p.last)? > 1 {
            return None;
        }
        p.last = frame;
        self.pending = Some(p);
        Some(p)
    }
    fn choose(&mut self, cancel: bool, copy: bool, open: bool) -> Option<Intent> {
        let p = self.pending?;
        if cancel || (copy && open) {
            self.clear();
            return None;
        }
        if p.first == p.last || !(copy || open) {
            return None;
        }
        self.clear();
        if copy {
            Some(Intent::Copy(p.site))
        } else {
            p.online.then_some(Intent::Open(p.site))
        }
    }
}

// Settings UI
use egui::Ui;
use extensions::Ctx;
use i18n::t;
use ui::{Theme, widgets as w};

fn visit(ui: &Ui, ctx: &Ctx) -> Option<AccountVisit> {
    let live = ui.ctx().input(|i| {
        i.viewport().focused.unwrap_or(i.raw.focused)
            && i.viewport().minimized != Some(true)
            && !i
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::WindowFocused(false)))
    });
    let visit = AccountVisit {
        owner: ctx.state.steam_id,
        epoch: ctx.state.launch_epoch,
        connection: ctx.state.connection_attempt,
    };
    (live && ctx.state.phase == client::state::Phase::LoggedIn
        && ctx.state.account != "demo" && visit.valid()).then_some(visit)
}

impl Handoff {
    pub(crate) fn request(&mut self, ui: &Ui, ctx: &Ctx, site: Site) {
        if client::STANDALONE_ARM {
            self.begin(
                site,
                visit(ui, ctx),
                ui.ctx().cumulative_frame_nr(),
                ctx.state.online(),
            );
        } else {
            #[cfg(test)]
            if let Some(intents) = &mut self.capture {
                intents.push(Intent::Open(site));
                return;
            }
            crate::links::open_http(site.url());
        }
    }

    pub(crate) fn family_trigger(&mut self, ui: &Ui, ctx: &Ctx, trigger: &egui::Response) {
        self.restore_origin(trigger);
        #[cfg(test)]
        if self.capture.is_some() {
            // A post-pass read_response can still resolve the preceding layout.
            // Bind the actual painted rectangle to this button and this pass.
            let key = egui::Id::unique(("family-web-test-hit", trigger.id));
            let pass = ui.ctx().cumulative_pass_nr();
            ui.ctx().data_mut(|d| d.insert_temp(key, (pass, trigger.interact_rect)));
        }
        if trigger.clicked() && self.pending.is_none() {
            self.request(ui, ctx, Site::Family);
            if self.pending.is_some() { self.origin = Some(trigger.id); }
        }
    }

    // Rendering and the choice are shared with the offline harness. Only show()
    // below dispatches an intent, so drawing tests never open a URL.
    fn paint_prompt(&mut self, ui: &Ui, t: &Theme, live: Option<AccountVisit>, online: bool) -> Option<Intent> {
        self.pending?;
        let Some(p) = self.current(live, ui.ctx().cumulative_frame_nr(), online) else {
            self.clear();
            return None;
        };
        let mut cancel = false;
        let mut copy = false;
        let mut open = false;
        let id = egui::Id::unique(("settings-web", p.first, p.site.url()));
        let modal = w::modal(ui.ctx(), id).show(ui.ctx(), |ui| {
            ui.set_width((ui.ctx().content_rect().width() - 72.0).clamp(1.0, 410.0));
            ui.label(w::text_bold(t!("Open in browser"), 18.0, t.text));
            let notice = if p.online {
                t!("Check which account is signed in to Steam in your browser before making changes.")
            } else {
                t!("Offline. Copy the link or reconnect and try again.")
            };
            ui.add(egui::Label::new(w::text(notice, 14.0, t.text)).wrap());
            ui.add(egui::Label::new(w::text(p.site.url(), 13.0, t.text_dim)).wrap());
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let back = w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Sm);
                if p.first == p.last {
                    back.request_focus();
                }
                cancel = back.clicked();
                copy = w::button(ui, t, None, t!("Copy link"), w::Kind::Secondary, w::Size::Sm).clicked();
                if p.online {
                    open = w::button(ui, t, None, t!("Open in browser"), w::Kind::Primary, w::Size::Sm).clicked();
                }
            });
        });
        cancel |= modal.should_close() || ui.ctx().input(|i| i.key_pressed(egui::Key::Escape));
        let origin = self.origin;
        let intent = self.choose(cancel, copy, open);
        if self.pending.is_none() {
            self.restore = origin;
            ui.ctx().request_repaint();
        }
        intent
    }

    pub(crate) fn show(&mut self, ui: &Ui, t: &Theme, ctx: &Ctx) -> bool {
        let intent = self.paint_prompt(ui, t, visit(ui, ctx), ctx.state.online());
        #[cfg(test)]
        if let Some(intents) = &mut self.capture {
            intents.extend(intent);
            return self.pending.is_some();
        }
        match intent {
            Some(Intent::Copy(site)) => ui.ctx().copy_text(site.url().into()),
            Some(Intent::Open(site))
                if site.url().starts_with("https://help.steampowered.com/") =>
            {
                crate::links::open_support(ui.ctx(), site.url())
            }
            Some(Intent::Open(site)) => crate::links::open_page(ui.ctx(), site.url()),
            None => {}
        }
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn visit(owner: u64) -> Option<AccountVisit> {
        Some(AccountVisit { owner, epoch: 9, connection: Some(4) })
    }

    fn prepared() -> Handoff {
        let mut h = Handoff::default();
        h.begin(Site::Guard, visit(7), 10, true);
        h
    }
    #[test]
    fn m29zt_embedded_child_family_web_handoff_reaches_dialog_and_returns_focus() {
        use crate::builtin::{settings::family_render_fixture::Frames, settings_account::AccountPages};
        use client::Event;
        use model::{Family, FamilyMember, FamilyRole, FamilyStatus};
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            for (width, zoom) in [(900.0, 1.0), (640.0, 1.35)] {
                let mut frames = Frames::new(width, zoom);
                let mut state = client::State::default();
                state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
                state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
                state.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
                let child = Event::Family { steam_id: 7, result: Ok(FamilyStatus {
                    role: FamilyRole::Child, family: Some(Family { id: 11, name: "Fixture".into(),
                        members: vec![FamilyMember { steam_id: 7, role: FamilyRole::Child, ..Default::default() }],
                        ..Default::default() }), ..Default::default() }) };
                state.apply(&child);
                let mut page = AccountPages::default();
                page.family_event(&child, &state);
                page.web.capture = Some(Vec::new());
                let key = egui::Id::unique("bp_family_submodal_open");
                let event = |pos, pressed| egui::Event::PointerButton { pos, pressed,
                    button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
                let rows = frames.paint(&mut page, &state, Some(17), vec![]);
                let rows = if rows.iter().any(|(label, _)| label.ends_with(t!("Open on Steam"))) { rows }
                    else { frames.paint(&mut page, &state, Some(17), vec![]) };
                let pos = rows.iter().find(|(label, _)| label.ends_with(t!("Open on Steam"))).expect("visible real child Steam trigger").1;
                let click = |frames: &mut Frames, page: &mut AccountPages, visit, pos: egui::Pos2| {
                    frames.paint(page, &state, Some(visit), vec![egui::Event::PointerMoved(pos), event(pos, true)]);
                    assert!(page.web.pending.is_none(), "a press alone must not hand off");
                    frames.paint(page, &state, Some(visit), vec![event(pos, false)]);
                };
                click(&mut frames, &mut page, 17, pos);
                if !client::STANDALONE_ARM {
                    assert_eq!(page.web.capture.as_deref(), Some(&[Intent::Open(Site::Family)][..]));
                    assert!(page.web.pending.is_none());
                    assert_ne!(frames.gui.data(|d| d.get_temp::<bool>(key)), Some(true));
                    continue;
                }
                let origin = page.web.origin.expect("actual initiating button");
                let rows = frames.paint(&mut page, &state, Some(17), vec![]);
                assert!(rows.iter().any(|(s, _)| s == t!("Cancel")));
                assert!(rows.iter().any(|(s, _)| s == t!("Copy link")));
                assert!(rows.iter().any(|(s, _)| s == t!("Open in browser")));
                assert_eq!(frames.gui.data(|d| d.get_temp::<bool>(key)), Some(true));
                // The existing controller bridge maps one B to this egui Escape.
                let esc = |pressed| egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                    pressed, repeat: false, modifiers: egui::Modifiers::NONE };
                frames.paint(&mut page, &state, Some(17), vec![esc(true)]);
                assert_eq!(frames.gui.data(|d| d.get_temp::<bool>(key)), Some(false));
                let returned = frames.paint(&mut page, &state, Some(17), vec![esc(false)]);
                assert!(frames.gui.memory(|m| m.has_focus(origin)));
                assert!(page.web.capture.as_ref().unwrap().is_empty());

                // Returning focus can scroll the family form. Two different buttons
                // carry this caption: use the painted opener, not its pre-dialog pixels.
                let hit_key = egui::Id::unique(("family-web-test-hit", origin));
                let (pass, opener) = frames.gui.data(|d| d.get_temp::<(u64, egui::Rect)>(hit_key))
                    .expect("returned family button");
                assert_eq!(pass.checked_add(1), Some(frames.gui.cumulative_pass_nr()),
                    "the original opener must be present in the final return pass");
                let fresh_pos = returned.iter().find_map(|(label, pos)| {
                    (label.ends_with(t!("Open on Steam")) && opener.contains(*pos))
                        .then_some(*pos)
                }).expect("the original button must still have a visible Steam label");
                click(&mut frames, &mut page, 17, fresh_pos);
                assert!(page.web.pending.is_some());
                assert_eq!(page.web.origin, Some(origin), "the same family button must reopen");
                frames.paint(&mut page, &state, None, vec![]); // PIN/drawer owns this frame
                let fresh_visit = frames.paint(&mut page, &state, Some(18), vec![]);
                assert!(page.web.pending.is_none() && page.web.restore.is_none());
                assert_eq!(frames.gui.data(|d| d.get_temp::<bool>(key)), Some(false));
                assert!(page.web.capture.as_ref().unwrap().is_empty());

                // A fresh visit may open a new prompt; losing window focus revokes it.
                // The release from that old gesture may neither reopen nor dispatch.
                let new_pos = fresh_visit.iter().find(|(label, _)| label.ends_with(t!("Open on Steam")))
                    .expect("visible family action in a new visit").1;
                click(&mut frames, &mut page, 18, new_pos);
                assert!(page.web.pending.is_some());
                frames.paint(&mut page, &state, Some(18), vec![egui::Event::WindowFocused(false)]);
                assert!(page.web.pending.is_none() && page.web.origin.is_none() && page.web.restore.is_none());
                let active = frames.paint(&mut page, &state, Some(18),
                    vec![egui::Event::WindowFocused(true), event(new_pos, false)]);
                assert!(page.web.pending.is_none());
                assert_eq!(frames.gui.data(|d| d.get_temp::<bool>(key)), Some(false));
                assert!(page.web.capture.as_ref().unwrap().is_empty());

                // A newly armed, explicit confirmation yields exactly one offline intent.
                let ready_pos = active.iter().find(|(label, _)| label.ends_with(t!("Open on Steam")))
                    .expect("visible family action after refocus").1;
                click(&mut frames, &mut page, 18, ready_pos);
                assert!(page.web.pending.is_some());
                let actions = frames.paint(&mut page, &state, Some(18), vec![]);
                // The first matching shape is the heading; the action follows the notice.
                let open_pos = actions.iter().rfind(|(label, _)| label == t!("Open in browser"))
                    .expect("visible confirmation action").1;
                frames.paint(&mut page, &state, Some(18), vec![egui::Event::PointerMoved(open_pos), event(open_pos, true)]);
                assert!(page.web.capture.as_ref().unwrap().is_empty());
                frames.paint(&mut page, &state, Some(18), vec![event(open_pos, false)]);
                assert!(page.web.pending.is_none());
                assert_eq!(page.web.capture.as_deref(), Some(&[Intent::Open(Site::Family)][..]));
                frames.paint(&mut page, &state, Some(18), vec![event(open_pos, false)]);
                assert_eq!(page.web.capture.as_deref(), Some(&[Intent::Open(Site::Family)][..]));
            }
        });
    }

    #[test]
    fn only_fixed_websites() {
        for site in [
            Site::Funds,
            Site::Email,
            Site::Faq,
            Site::Guard,
            Site::Devices,
            Site::Password,
            Site::Phone,
            Site::Family,
        ] {
            let s = site.url();
            assert!(
                s.starts_with("https://help.steampowered.com/")
                    || s.starts_with("https://store.steampowered.com/")
            );
            assert!(!s.contains(['?', '#', '@']));
        }
    }
    #[test]
    fn single_consent() {
        let mut h = prepared();
        assert_eq!(h.choose(false, false, true), None);
        h.begin(Site::Email, visit(7), 10, true);
        h.current(visit(7), 11, true).unwrap();
        assert_eq!(
            h.choose(false, false, true),
            Some(Intent::Open(Site::Guard))
        );
        assert_eq!(h.choose(false, false, true), None);
    }
    #[test]
    fn cancel_wins() {
        for buttons in [
            (true, false, true),
            (true, true, false),
            (false, true, true),
        ] {
            let mut h = prepared();
            h.current(visit(7), 11, true).unwrap();
            assert_eq!(h.choose(buttons.0, buttons.1, buttons.2), None);
            assert!(h.pending.is_none());
        }
    }
    #[test]
    fn stale_prompt_dropped() {
        for (id, n, on) in [
            (8, 11, true),
            (0, 11, true),
            (7, 12, true),
            (7, 9, true),
            (7, 11, false),
        ] {
            let mut h = prepared();
            assert!(h.current(visit(id), n, on).is_none());
            assert!(h.current(visit(7), 11, true).is_none());
            assert_eq!(h.choose(false, false, true), None);
        }
    }
    #[test]
    fn a_new_login_or_connection_cannot_reuse_fixed_link_consent() {
        let original = visit(7).unwrap();
        for stale in [
            None,
            Some(AccountVisit { epoch: 10, ..original }),
            Some(AccountVisit { connection: Some(5), ..original }),
            Some(AccountVisit { connection: None, ..original }),
        ] {
            let mut h = prepared();
            assert!(h.current(stale, 11, true).is_none());
            assert_eq!(h.choose(false, true, false), None);
            assert!(h.current(Some(original), 11, true).is_none());
        }
        for invalid in [
            AccountVisit { epoch: 0, ..original },
            AccountVisit { connection: Some(0), ..original },
        ] {
            let mut h = Handoff::default();
            h.begin(Site::Guard, Some(invalid), 11, true);
            assert!(h.pending.is_none());
        }
        let mut h = Handoff::default();
        let fresh = Some(AccountVisit { epoch: 10, ..original });
        h.begin(Site::Guard, fresh, 20, true);
        assert_eq!(h.choose(false, false, true), None);
        assert!(h.current(fresh, 21, true).is_some());
        assert_eq!(h.choose(false, false, true), Some(Intent::Open(Site::Guard)));
    }

    #[test]
    fn offline_copy_only() {
        for copy in [false, true] {
            let mut h = Handoff::default();
            h.begin(Site::Email, visit(0), 10, false);
            assert!(h.pending.is_none());
            h.begin(Site::Email, visit(7), 10, false);
            h.current(visit(7), 11, false).unwrap();
            assert_eq!(
                h.choose(false, copy, !copy),
                copy.then_some(Intent::Copy(Site::Email))
            );
            assert!(h.pending.is_none());
        }
    }
    #[test]
    fn failure_needs_fresh_action() {
        let mut h = prepared();
        h.current(visit(7), 11, true).unwrap();
        let mut attempts = 0;
        for _ in 0..50 {
            if let Some(Intent::Open(_)) = h.choose(false, false, true) {
                attempts += 1;
            }
        }
        assert_eq!(attempts, 1);
        h.begin(Site::Guard, visit(7), 80, true);
        h.current(visit(7), 81, true).unwrap();
        assert_eq!(
            h.choose(false, true, false),
            Some(Intent::Copy(Site::Guard))
        );
        h.begin(Site::Guard, visit(7), 82, true);
        h.clear();
        assert!(h.current(visit(7), 83, true).is_none());
    }
}
