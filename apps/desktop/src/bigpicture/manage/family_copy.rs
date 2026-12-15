//! Preferred Steam Family copy. This is independent of the local installation.
use super::super::{handoff, identity};
use super::*;
use crate::odin_resume::{Input, InputStamp};
use client::{Event, State};
use model::{Family, SteamId};
use std::sync::atomic::{AtomicU64, Ordering};

type Key = (SteamId, AppId);

// The desktop request counter starts at zero. Keep controller requests distinct
// across page exits, changes of installation and reconstruction of ManageState.
static NEXT: AtomicU64 = AtomicU64::new(1 << 63);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    key: Key,
    family: u64,
    lender: SteamId,
}

#[derive(Debug, PartialEq, Eq)]
struct CopyInfo {
    owner: SteamId,
    extras: Vec<(AppId, String)>,
}

#[derive(Debug, PartialEq, Eq)]
struct Catalog {
    key: Key,
    family: u64,
    preferred: Option<SteamId>,
    copies: Vec<CopyInfo>,
    common: usize,
    complete: bool,
}

impl Catalog {
    fn read(state: &State, key: Key) -> Option<Self> {
        if identity::viewer(state)? != key.0 {
            return None;
        }
        let family = identity::selectable_family(state, key.1)?;
        Self::build(family, key)
    }

    fn build(family: &Family, key: Key) -> Option<Self> {
        let owners = family.copies(key.1, key.0);
        if owners.len() < 2 {
            return None;
        }
        let mut common = std::collections::BTreeSet::new();
        let mut complete = family.shared_dlc_complete;
        let mut copies = Vec::new();
        for &owner in &owners {
            let mut extras = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            for item in family.dlc_of(key.1, owner) {
                if item.app_id == 0 || item.app_id == key.1 || !seen.insert(item.app_id) {
                    complete = false;
                    continue;
                }
                if owners.iter().all(|id| item.owners.contains(id)) {
                    common.insert(item.app_id);
                } else {
                    let name = item
                        .name
                        .chars()
                        .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                        .take(72)
                        .collect();
                    extras.push((item.app_id, name));
                }
            }
            copies.push(CopyInfo { owner, extras });
        }
        Some(Self {
            key,
            family: family.id,
            preferred: family.preferred_copy(key.1),
            copies,
            common: common.len(),
            complete,
        })
    }

    fn target(&self, lender: SteamId) -> Option<Target> {
        (lender != 0 && Some(lender) != self.preferred && self.copies.iter().any(|c| c.owner == lender))
            .then_some(Target { key: self.key, family: self.family, lender })
    }
}

#[derive(Clone, Copy)]
struct Review {
    lender: SteamId,
    frame: u64,
    seen: u64,
    wake: Option<InputStamp>,
}

#[derive(Default)]
pub(super) struct Panel {
    catalog: Option<Catalog>,
    review: Option<Review>,
    pending: Option<(u64, Target)>,
    loading: bool,
    waiting_since: Option<Instant>,
    refresh: bool,
    notice: Option<&'static str>,
}

impl Panel {
    fn revisit(&mut self, enabled: bool, frame: u64, wake: Option<InputStamp>) {
        if let Some(r) = &mut self.review {
            if !enabled || r.wake != wake || frame < r.seen || frame > r.seen.saturating_add(1) {
                self.review = None;
            } else {
                r.seen = frame;
            }
        }
    }

    fn select(&mut self, lender: SteamId, frame: u64, wake: Option<InputStamp>) {
        if self.pending.is_none()
            && !self.loading
            && !self.refresh
            && self.catalog.as_ref().is_some_and(|c| c.target(lender).is_some())
        {
            self.review = Some(Review { lender, frame, seen: frame, wake });
            self.notice = None;
        }
    }

    // A matching row in a later frame is still not proof that its DLC, owner
    // set, or preferred lender stayed the same. Re-read at the final action.
    fn confirm(&mut self, live: Option<&Catalog>, frame: u64, wake: Option<InputStamp>) -> Option<(u64, Target)> {
        let review = self.review.take()?;
        if self.pending.is_some()
            || self.loading
            || self.refresh
            || frame <= review.frame
            || wake != review.wake
            || live != self.catalog.as_ref()
        {
            return None;
        }
        let target = live?.target(review.lender)?;
        let request = (NEXT.fetch_add(1, Ordering::Relaxed), target);
        self.pending = Some(request);
        self.waiting_since = Some(Instant::now());
        Some(request)
    }

    fn receipt(&mut self, request: u64, target: Target) -> bool {
        if self.pending != Some((request, target)) {
            return false;
        }
        self.pending = None;
        self.waiting_since = None;
        true
    }

    pub(super) fn clear_view(&mut self) {
        self.catalog = None;
        self.review = None;
        self.notice = None;
    }
}

impl ManageState {
    pub(in crate::bigpicture) fn dismiss_family(&mut self) {
        self.family_details = None;
        self.family_copy.clear_view();
    }

    pub(in crate::bigpicture) fn family_event(&mut self, event: &Event, me: SteamId) {
        let panel = &mut self.family_copy;
        match event {
            Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })
            | Event::LoggedOut { .. }
            | Event::LoggedIn { .. }
            | Event::LoginFailed(_)
            | Event::ConnectionError { .. }
            | Event::LoginCancelled => {
                self.family_details = None;
                *panel = Panel { refresh: true, ..Default::default() };
            }
            Event::Family { steam_id, result } if me != 0 && me == *steam_id => {
                let reviewing = panel.review.is_some();
                panel.clear_view();
                panel.loading = false;
                if let Some((_, target)) = panel.pending {
                    if !result.as_ref().ok().and_then(|s| s.family.as_ref()).is_some_and(|group| {
                        group.id == target.family
                            && group.shared_available
                            && group.copies(target.key.1, me).contains(&target.lender)
                    }) {
                        panel.pending = None;
                    }
                }
                if panel.pending.is_none() {
                    panel.waiting_since = None;
                }
                panel.refresh = result.is_err();
                if result.is_err() {
                    panel.notice = Some(t!("Unable to load family copies. Try again."));
                } else if reviewing {
                    panel.notice = Some(t!("Family details changed. Review the copies again."));
                }
            }
            Event::PreferredCopyChanged { request_id, steam_id, family_id, app_id, lender, result }
                if me != 0 && me == *steam_id =>
            {
                let key = (me, *app_id);
                let matched = panel.receipt(*request_id, Target { key, family: *family_id, lender: *lender });
                // State::apply also accepts desktop changes. Never leave a stale
                // selection armed, or treat an unrelated reply as our success.
                if !matched && result.is_ok() && *request_id >= (1 << 63) {
                    panel.refresh = true;
                }
                if self.family_details == Some(key) && (matched || result.is_ok()) {
                    panel.clear_view();
                    if matched {
                        panel.notice = Some(if result.is_ok() {
                            t!("Preferred copy updated.")
                        } else {
                            t!("Steam did not accept the change. Select a copy to try again.")
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

impl BigPicture {
    pub(in crate::bigpicture) fn cancel_family_review(&mut self) -> bool {
        let Page::GameManage(app) = self.page() else { return false };
        let Some(key) = self.manage.family_details.filter(|k| k.1 == app) else { return false };
        if let Some(r) = self.manage.family_copy.review.take() {
            self.focus.current = Some(Id::unique(("family-owner", key, r.lender)));
        } else if self.focus.current == Some(Id::unique(("family-source", key)))
            || self.focus.current == Some(Id::unique(("family-refresh", key)))
            || self.manage.family_copy.catalog.as_ref().is_some_and(|book| {
                book.key == key && book.copies.iter().any(|c| {
                    self.focus.current == Some(Id::unique(("family-owner", key, c.owner)))
                })
            })
        {
            self.manage.dismiss_family();
            self.focus.current = Some(Id::unique(("family-source", key)));
        } else {
            return false;
        }
        self.focus.moved = true;
        true
    }
}

fn note(ui: &Ui, f: &Frame, y: &mut f32, left: f32, width: f32, text: &str) {
    *y = paint::wrapped(ui.painter(), pos2(left, *y), text, w::font(19.0 * f.s), f.t.text_dim, width, usize::MAX)
        .bottom()
        + 12.0 * f.s;
}

pub(super) fn show(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, key: Key, y: &mut f32, left: f32, width: f32) {
    let step = 66.0 * f.s;
    let height = 58.0 * f.s;
    let row = |top| Rect::from_min_size(pos2(left, top), vec2(width, height));
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let wake = input.as_ref().map(Input::stamp);
    let frame = ui.ctx().cumulative_frame_nr();
    let enabled = bp.page() == Page::GameManage(key.1)
        && identity::viewer(&f.app.state) == Some(key.0)
        && !f.app.demo
        && !f.app.exiting
        && ui.is_enabled()
        && f.app.state.online()
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.launch_dialog
        && bp.manage.review.is_none()
        && !bp.manage.confirm_uninstall
        && bp.manage.launch.is_none()
        && handoff::focused(ui.ctx());

    let panel = &mut bp.manage.family_copy;
    panel.revisit(enabled, frame, wake);
    // A timeout is not a rejection. Require a fresh read, never resend a write.
    if let Some(start) = panel.waiting_since {
        let left = Duration::from_secs(30).saturating_sub(start.elapsed());
        if left.is_zero() {
            *panel = Panel {
                refresh: true,
                notice: Some(t!("No response. Refresh family copies before trying again.")),
                ..Default::default()
            };
        } else {
            ui.ctx().request_repaint_after(left);
        }
    }
    if let Some(text) = panel.notice {
        note(ui, f, y, left, width, text);
    }
    if panel.loading || panel.pending.is_some() {
        note(ui, f, y, left, width, t!("Updating Steam Family…"));
        return;
    }
    if !enabled {
        return;
    }
    if panel.review.is_none() {
        let action = if f.app.state.family.is_none() { t!("Load family copies") } else { t!("Refresh family copies") };
        let refresh =
            compact_row(bp, ui, f, Id::unique(("family-refresh", key)), row(*y), icons::REFRESH, action, "").activated;
        *y += step;
        if refresh && !bp.focus.moved {
            bp.manage.family_copy.clear_view();
            bp.manage.family_copy.loading = true;
            bp.manage.family_copy.waiting_since = Some(Instant::now());
            f.app.client.send(Command::LoadFamily { language: i18n::language().steam_name().to_owned() });
            return;
        }
    }
    if bp.manage.family_copy.refresh {
        return;
    }
    let panel = &mut bp.manage.family_copy;
    if panel.catalog.is_none() {
        panel.catalog = Catalog::read(&f.app.state, key);
    }
    let Some(book) = panel.catalog.take() else { return };
    if book.key != key {
        panel.clear_view();
        return;
    }
    if book.complete {
        note(ui, f, y, left, width, &t!("+ {n} DLC in common to all copies in the Steam Family", n = book.common));
    } else {
        note(ui, f, y, left, width, t!("Some DLC details are unavailable."));
    }
    let cancel_id = Id::unique(("family-cancel", key));
    if let Some(review) = panel.review {
        let label = identity::label(&f.app.state, review.lender);
        let question = t!("Set the copy from {member} as your preferred copy for this game on Steam?", member = label);
        note(ui, f, y, left, width, &question);
        bp.manage.family_copy.catalog = Some(book);
        if frame <= review.frame.saturating_add(1) {
            bp.focus.current = Some(cancel_id);
            bp.focus.moved = true;
        }
        let cancel = compact_row(bp, ui, f, cancel_id, row(*y), icons::X, t!("Cancel"), "").activated;
        *y += step;
        let confirm = compact_row(
            bp,
            ui,
            f,
            Id::unique(("family-confirm", key, review.lender, review.frame)),
            row(*y),
            icons::CHECK,
            t!("Confirm preferred copy"),
            "",
        )
        .activated;
        *y += step;
        if cancel {
            bp.cancel_family_review();
        } else if confirm && !bp.focus.moved && frame > review.frame {
            let live = Catalog::read(&f.app.state, key);
            let panel = &mut bp.manage.family_copy;
            if let Some((request_id, target)) = panel.confirm(live.as_ref(), frame, wake) {
                let send = || {
                    f.app.client.send(Command::SetPreferredLender {
                        request_id,
                        family_id: target.family,
                        app_id: target.key.1,
                        lender: target.lender,
                    })
                };
                let sent = match (input, wake) {
                    (Some(input), Some(stamp)) => input.if_current(stamp, send).is_some(),
                    (None, None) => {
                        send();
                        true
                    }
                    _ => false,
                };
                if !sent {
                    panel.pending = None;
                    panel.waiting_since = None;
                    panel.notice = Some(t!("Family details changed. Review the copies again."));
                }
            } else {
                panel.clear_view();
                panel.notice = Some(t!("Family details changed. Review the copies again."));
            }
            bp.focus.current = Some(Id::unique(("family-source", key)));
            bp.focus.moved = true;
        }
        return;
    }
    let mut choice = None;
    for copy in &book.copies {
        let current = Some(copy.owner) == book.preferred;
        let label = identity::label(&f.app.state, copy.owner);
        let picked = compact_row(
            bp,
            ui,
            f,
            Id::unique(("family-owner", key, copy.owner)),
            row(*y),
            if current { icons::STAR } else { icons::USERS },
            &label,
            if current { t!("PREFERRED COPY") } else { t!("Select") },
        )
        .activated;
        *y += step;
        if !copy.extras.is_empty() {
            let mut list = copy
                .extras
                .iter()
                .take(3)
                .map(|(app, name)| if name.trim().is_empty() { format!("#{app}") } else { format!("{name} (#{app})") })
                .collect::<Vec<_>>();
            if copy.extras.len() > 3 {
                list.push(t!("+{n} more", n = copy.extras.len() - 3));
            }
            note(ui, f, y, left, width, &t!("DLC not shared by every copy: {items}", items = list.join(" · ")));
        } else if book.complete {
            let text = if book.common == 0 { t!("Base game only") } else { t!("Only the common DLC") };
            note(ui, f, y, left, width, text);
        }
        if picked && !current && !bp.focus.moved {
            choice = Some(copy.owner);
        }
    }
    let panel = &mut bp.manage.family_copy;
    panel.catalog = Some(book);
    if let Some(lender) = choice {
        panel.select(lender, frame, wake);
        bp.focus.current = Some(cancel_id);
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group() -> Family {
        Family {
            id: 12,
            shared_available: true,
            shared: vec![model::SharedApp { app_id: 91, owners: vec![8, 7], ..Default::default() }],
            preferred: vec![(91, 7)],
            shared_dlc_complete: true,
            shared_dlc: vec![
                model::SharedDlc { app_id: 92, parent: 91, name: "共享".into(), owners: vec![7, 8] },
                model::SharedDlc { app_id: 93, parent: 91, name: "专属".into(), owners: vec![8] },
            ],
            ..Default::default()
        }
    }

    fn ready() -> Panel {
        let mut p = Panel { catalog: Catalog::build(&group(), (7, 91)), ..Default::default() };
        p.select(8, 10, None);
        p
    }

    #[test]
    fn family_copy_shows_differences_and_never_assumes_complete_dlc() {
        let mut family = group();
        family.shared_dlc_complete = false;
        let book = Catalog::build(&family, (7, 91)).unwrap();
        assert_eq!(book.copies[0].owner, 7);
        assert_eq!(book.common, 1);
        assert!(!book.complete);
        assert_eq!(book.copies[1].extras, vec![(93, "专属".to_owned())]);
        assert!(book.target(7).is_none() && book.target(99).is_none());
    }

    #[test]
    fn family_copy_requires_a_distinct_confirmation_of_the_same_snapshot() {
        let live = Catalog::build(&group(), (7, 91));
        assert!(ready().confirm(live.as_ref(), 10, None).is_none());
        let mut cancelled = ready();
        cancelled.clear_view();
        assert!(cancelled.confirm(live.as_ref(), 11, None).is_none());
        let mut group = group();
        group.shared_dlc.clear();
        assert!(ready().confirm(Catalog::build(&group, (7, 91)).as_ref(), 11, None).is_none());
        group.shared[0].owners = vec![7];
        assert!(ready().confirm(Catalog::build(&group, (7, 91)).as_ref(), 11, None).is_none());
        let mut p = ready();
        let (request, target) = p.confirm(live.as_ref(), 11, None).unwrap();
        assert!(p.confirm(live.as_ref(), 12, None).is_none());
        assert!(!p.receipt(request - 1, target));
        assert!(!p.receipt(request, Target { key: (8, 91), ..target }));
        assert!(!p.receipt(request, Target { key: (7, 92), ..target }));
        assert!(!p.receipt(request, Target { lender: 7, ..target }));
        assert!(!p.receipt(request, Target { family: 13, ..target }));
        assert!(p.receipt(request, target));
        assert!(!p.receipt(request, target));
    }

    #[test]
    fn family_copy_skipped_frames_and_lost_focus_cancel_without_submit() {
        let mut p = ready();
        p.revisit(true, 11, None);
        assert!(p.review.is_some());
        p.revisit(true, 13, None);
        assert!(p.review.is_none() && p.pending.is_none());
        let mut p = ready();
        p.revisit(false, 11, None);
        assert!(p.review.is_none() && p.pending.is_none());
    }

    #[test]
    fn family_copy_login_boundary_discards_pending_and_old_reply() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let (request_id, _) = state.family_copy.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        state.family_event(&Event::Link(client::Link::Offline), 7);
        state.family_event(
            &Event::PreferredCopyChanged {
                steam_id: 7,
                family_id: 12,
                app_id: 91,
                lender: 8,
                request_id,
                result: Ok(()),
            },
            9,
        );
        assert!(state.family_details.is_none());
        assert!(state.family_copy.pending.is_none() && state.family_copy.notice.is_none());
    }
}
