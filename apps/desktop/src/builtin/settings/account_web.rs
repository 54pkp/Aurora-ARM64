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

#[derive(Default)]
pub(crate) struct Handoff {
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
    }

    fn begin(&mut self, site: Site, visit: Option<AccountVisit>, frame: u64, online: bool) {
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
            crate::links::open_http(site.url());
        }
    }

    pub(crate) fn show(&mut self, ui: &Ui, t: &Theme, ctx: &Ctx) {
        if self.pending.is_none() {
            return;
        }
        let Some(p) = self.current(
            visit(ui, ctx),
            ui.ctx().cumulative_frame_nr(),
            ctx.state.online(),
        ) else {
            return;
        };
        let mut cancel = false;
        let mut copy = false;
        let mut open = false;
        let id = egui::Id::unique(("settings-web", p.first, p.site.url()));
        let modal = w::modal(ui.ctx(), id).show(ui.ctx(), |ui| {
            ui.set_width(410.0);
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
        match self.choose(cancel, copy, open) {
            Some(Intent::Copy(site)) => ui.ctx().copy_text(site.url().into()),
            Some(Intent::Open(site))
                if site.url().starts_with("https://help.steampowered.com/") =>
            {
                crate::links::open_support(ui.ctx(), site.url())
            }
            Some(Intent::Open(site)) => crate::links::open_page(ui.ctx(), site.url()),
            None => {}
        }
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
