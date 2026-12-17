//! Read-only session evidence. No catalog fetches, file scans, or mutations.
use super::{Place, BigPicture, Frame, Page, compact_row, heading, paint};
use client::{Event, hub::Response, read_cache::ReadCache};
use egui::{Align2, Color32, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, SteamId};
use ui::{icons, widgets as w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeError {
    Subscribe,
    Unsubscribe,
}

#[derive(Default)]
struct Record {
    app: AppId,
    title: String,
    related: Vec<(u64, String)>,
    // A missing time_subscribed is not proof of an unsubscribe.
    detail_subscribed: bool,
    detail_failed: bool,
    change: Option<bool>,
    change_error: Option<ChangeError>,
    download: Option<bool>,
}

impl Record {
    fn display_title<'a>(&'a self, fallback: &'a str) -> &'a str {
        if self.title.is_empty() { fallback } else { &self.title }
    }

    fn subscription(&self) -> Option<bool> {
        self.change.or(self.detail_subscribed.then_some(true))
    }

    fn summary(&self) -> &'static str {
        if let Some(err) = self.change_error {
            return match err {
                ChangeError::Subscribe => t!("Subscribe failed"),
                ChangeError::Unsubscribe => t!("Unsubscribe failed"),
            };
        }
        if self.subscription() == Some(false) {
            t!("Unsubscribed")
        } else if self.download == Some(false) {
            t!("Last download failed")
        } else if self.subscription().is_none() && self.download == Some(true) {
            t!("Last download succeeded")
        } else {
            self.status()
        }
    }

    fn change_error_notice(&self) -> Option<&'static str> {
        match self.change_error {
            Some(ChangeError::Subscribe) => Some(t!("Last subscribe request failed. Subscription state was not changed.")),
            Some(ChangeError::Unsubscribe) => Some(t!("Last unsubscribe request failed. Subscription state was not changed.")),
            None => None,
        }
    }

    fn status(&self) -> &'static str {
        match self.subscription() {
            Some(true) => t!("Subscribed"),
            Some(false) => t!("Unsubscribed"),
            None => t!("Subscription unknown"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListAnchor {
    owner: SteamId,
    app: AppId,
    item: u64,
    neighbor: Option<u64>,
}

// Remember only the edge we followed. The parent's title for a dependency
// is not an independent Workshop record or evidence of a subscription.
#[derive(Clone, Copy)]
struct DependencyLink {
    app: AppId,
    parent: u64,
    child: u64,
}

#[derive(Default)]
pub(crate) struct History {
    owner: SteamId,
    language: &'static str,
    disconnected: bool,
    items: ReadCache<u64, Record, 96>,
    errors: ReadCache<AppId, bool, 32>,
    blocked: ReadCache<(AppId, u64), (), 96>,
    list_anchor: Option<ListAnchor>,
    dependency: Option<DependencyLink>,
    restore_on_list: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessState {
    Ready,
    Unauthenticated,
    AccountChanged,
    Invalid,
}

fn access_state(
    exiting: bool,
    demo: bool,
    viewer: Option<SteamId>,
    page_owner: SteamId,
    app: AppId,
    allowed: bool,
) -> AccessState {
    if exiting || app == 0 {
        return AccessState::Invalid;
    }
    if viewer.is_some_and(|v| v != page_owner) {
        return AccessState::AccountChanged;
    }
    if demo || viewer.is_none() || page_owner == 0 || !allowed {
        return AccessState::Unauthenticated;
    }
    AccessState::Ready
}

fn connection_notice(link: &client::Link) -> Option<&'static str> {
    match link {
        client::Link::Online => None,
        client::Link::Reconnecting { .. } => Some(t!("Reconnecting. Workshop updates will resume when online.")),
        client::Link::Offline => Some(t!("Offline. Showing cached Workshop records only.")),
    }
}

fn title(s: &str) -> String {
    let clean: String = s
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .skip_while(|c| c.is_whitespace())
        .take(96)
        .collect();
    clean.trim().to_owned()
}

fn format_item_label(id: u64, name: &str) -> String {
    if name.is_empty() { format!("#{id}") } else { format!("#{id}  {name}") }
}

fn format_detail_header(id: u64, state: &str, name: &str) -> String {
    if name.is_empty() { format!("#{id} · {state}") } else { format!("#{id} · {state}  {name}") }
}

fn adjacent_neighbor(ids: &[u64], id: u64) -> Option<u64> {
    let pos = ids.iter().position(|&x| x == id)?;
    ids.get(pos + 1).copied().or_else(|| pos.checked_sub(1).and_then(|i| ids.get(i).copied()))
}

fn resolve_list_target(owner: SteamId, app: AppId, ids: &[u64], anchor: Option<ListAnchor>, back_id: Id) -> Id {
    if let Some(a) = anchor.filter(|a| a.owner == owner && a.app == app) {
        if ids.contains(&a.item) {
            return item_row_id(owner, app, a.item);
        }
        if let Some(next) = a.neighbor.filter(|n| ids.contains(n)) {
            return item_row_id(owner, app, next);
        }
    }
    ids.first().map(|&id| item_row_id(owner, app, id)).unwrap_or(back_id)
}

impl History {
    pub(crate) fn bind(&mut self, owner: SteamId) {
        if self.owner != owner {
            *self = Self { owner, language: self.language, ..Default::default() };
        }
    }

    pub(crate) fn set_language(&mut self, language: &'static str) {
        if self.language == language {
            return;
        }
        self.language = language;
        for row in self.items.values_mut() {
            row.title.clear();
            for (_, name) in &mut row.related {
                name.clear();
            }
        }
    }

    fn hide(&mut self, app: AppId, file: u64) {
        self.blocked.insert((app, file), ());
        self.items.retain(|id, row| *id != file || (row.app != 0 && row.app != app));
        // Remove the actual cached text. A later eviction from the bounded
        // visibility cache must not unmask an old parent's title.
        for parent in self.items.values_mut().filter(|row| row.app == app) {
            parent.related.retain(|(child, _)| *child != file);
        }
    }

    pub(crate) fn event(&mut self, event: &Event) {
        match event {
            Event::LoggedOut { .. }
            | Event::LoginFailed(_)
            | Event::ConnectionError { .. }
            | Event::LoginCancelled => {
                *self = Self { language: self.language, ..Default::default() };
                return;
            }
            Event::LoggedIn { steam_id, account } => {
                // Both account switches and same-account reconnects start a fresh
                // session; prior Workshop records or errors may be stale.
                let next = if account == "demo" { 0 } else { *steam_id };
                *self = Self { owner: next, language: self.language, ..Default::default() };
                return;
            }
            Event::Link(link) => {
                if matches!(link, client::Link::Online) {
                    if self.disconnected {
                        *self = Self { owner: self.owner, language: self.language, ..Default::default() };
                    }
                } else {
                    self.disconnected = true;
                }
                return;
            }
            _ => {}
        }
        if self.owner == 0 { return; }
        match event {
            Event::Hub(Response::Item { file_id, language, result: Ok(item) }) => {
                if !self.language.is_empty() && language != self.language { return; }
                let e = &item.entry;
                if *file_id == 0 || *file_id != e.id || e.app_id == 0 || item.file_type != 0 { return; }
                if item.banned || e.mature || e.spoiler {
                    self.hide(e.app_id, *file_id);
                    return;
                }
                if self.items.get(file_id).is_some_and(|r| r.app != 0 && r.app != e.app_id)
                    || self.blocked.contains_key(&(e.app_id, *file_id)) { return; }
                let same_app = |child: &&client::hub::FileEntry| {
                    child.id != 0 && child.id != e.id && child.app_id == e.app_id
                };
                // Filter unsafe duplicates before picking any display title.
                for child in item.required.iter().filter(same_app).filter(|c| c.mature || c.spoiler) {
                    self.hide(e.app_id, child.id);
                }
                let mut related = Vec::<(u64, String)>::new();
                for child in item.required.iter().filter(same_app) {
                    if child.mature || child.spoiler || self.blocked.contains_key(&(e.app_id, child.id))
                        || self.items.get(&child.id).is_some_and(|r| r.app != 0 && r.app != e.app_id) { continue; }
                    if let Some((_, name)) = related.iter_mut().find(|(id, _)| *id == child.id) {
                        if name.is_empty() { *name = title(&child.title); }
                    } else if related.len() < 32 && !item.required.iter().any(|c| {
                        c.id == child.id && c.app_id == e.app_id && (c.mature || c.spoiler)
                    }) {
                        related.push((child.id, title(&child.title)));
                    }
                }
                let row = self.items.get_or_default(*file_id);
                row.app = e.app_id;
                let fresh_title = title(&e.title);
                if !fresh_title.is_empty() {
                    row.title = fresh_title;
                }
                row.detail_failed = false;
                row.detail_subscribed = item.subscribed;
                for (cid, name) in &mut related {
                    if name.is_empty() && let Some((_, prev)) = row.related.iter().find(|(id, _)| *id == *cid) {
                        *name = prev.clone();
                    }
                }
                row.related = related;
            }
            Event::Hub(Response::Item { file_id, language, result: Err(_) }) if *file_id != 0 => {
                if !self.language.is_empty() && language != self.language { return; }
                // Errors contain no AppId. Do not infer one from a parent or
                // carry an unbound error into a future item or session.
                if let Some(row) = self.items.get_mut(file_id).filter(|r| r.app != 0) {
                    row.detail_failed = true;
                }
            }
            Event::WorkshopSubscribed { file_id, result: Ok(()) }
            | Event::WorkshopUnsubscribed { file_id, result: Ok(()) } if *file_id != 0 => {
                // These events carry no app id. Wait for a matching detail or report.
                let known = self.items.get(file_id).map(|row| row.app).unwrap_or(0);
                if self.blocked.iter().any(|(&(app, id), _)| id == *file_id && (known == 0 || known == app)) {
                    return;
                }
                let sub = matches!(event, Event::WorkshopSubscribed { .. });
                let row = self.items.get_or_default(*file_id);
                if sub && row.change == Some(false) {
                    // Re-subscribing after an explicit unsubscribe invalidates prior transfer state.
                    row.download = None;
                }
                row.change = Some(sub);
                row.change_error = None;
            }
            Event::WorkshopSubscribed { file_id, result: Err(_) }
            | Event::WorkshopUnsubscribed { file_id, result: Err(_) } if *file_id != 0 => {
                // Only attach a mutation error to an already-observed, non-blocked item
                // without altering its last-known subscription state.
                let known = self.items.get(file_id).map(|row| row.app).unwrap_or(0);
                if known == 0 || self.blocked.contains_key(&(known, *file_id)) {
                    return;
                }
                let err = if matches!(event, Event::WorkshopSubscribed { .. }) {
                    ChangeError::Subscribe
                } else {
                    ChangeError::Unsubscribe
                };
                if let Some(row) = self.items.get_mut(file_id).filter(|r| r.app == known) {
                    row.change_error = Some(err);
                }
            }
            Event::WorkshopSync { app_id, result } if *app_id != 0 => {
                if result.is_err() {
                    self.errors.insert(*app_id, true);
                } else {
                    self.errors.retain(|id, _| id != app_id);
                }
                if let Ok(report) = result {
                    // Reports omit unchanged items. They do not prove a subscription
                    // or a usable installation, and carry no title visibility flags.
                    for (id, ok) in report.downloaded.iter().map(|a| (a.0, true))
                        .chain(report.failed.iter().map(|a| (a.0, false))) {
                        if id == 0 || self.blocked.contains_key(&(*app_id, id)) { continue; }
                        if self.items.get(&id).is_some_and(|r| r.app != 0 && r.app != *app_id) { continue; }
                        let row = self.items.get_or_default(id);
                        row.app = *app_id;
                        row.download = Some(ok);
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn has(&self, app: AppId) -> bool {
        app != 0 && (self.errors.get(&app) == Some(&true) || self.items.values().any(|r| r.app == app))
    }

    fn allows(&self, demo: bool, session_owner: SteamId, page_owner: SteamId, app: AppId) -> bool {
        !demo && page_owner != 0 && page_owner == session_owner && page_owner == self.owner && app != 0
    }

    fn detail(&self, app: AppId, id: u64) -> Option<&Record> {
        if app == 0 || id == 0 || self.blocked.contains_key(&(app, id)) { return None; }
        self.items.get(&id).filter(|r| r.app == app)
    }

    fn listed_ids(&self, app: AppId) -> Vec<u64> {
        if app == 0 { return Vec::new(); }
        let mut ids: Vec<_> = self.items.iter()
            .filter(|&(id, r)| r.app == app && !self.blocked.contains_key(&(app, *id)))
            .map(|(&id, r)| {
                let tier = match r.subscription() {
                    Some(true) => 0u8,
                    None => 1,
                    Some(false) => 2,
                };
                (tier, id)
            })
            .collect();
        ids.sort_unstable();
        ids.into_iter().map(|(_, id)| id).collect()
    }

    fn visible_dependencies(&self, app: AppId, parent: u64) -> impl Iterator<Item = (u64, &str)> {
        self.detail(app, parent).into_iter().flat_map(|item| &item.related)
            .filter(move |&(child, _)| !self.blocked.contains_key(&(app, *child))
                && !self.items.get(child).is_some_and(|r| r.app != 0 && r.app != app))
            .map(|(child, name)| (*child, name.as_str()))
    }

    fn dependency_context(&self, app: AppId, id: u64) -> Option<(u64, &str)> {
        let link = self.dependency.filter(|link| link.app == app && link.child == id)?;
        // Revalidate on every frame, including after a refresh or eviction.
        self.visible_dependencies(app, link.parent)
            .find(|&(child, _)| child == id)
            .map(|(_, name)| (link.parent, name))
    }

    fn related_rows(&self, app: AppId, id: u64) -> Vec<(u64, String, &'static str)> {
        self.visible_dependencies(app, id)
            .map(|(child, name)| {
                let cached = self.detail(app, child);
                let label = cached.map_or(name, |r| r.display_title(name)).to_owned();
                let state = cached.map_or(t!("Details not cached"), Record::summary);
                (child, label, state)
            })
            .collect()
    }

    fn missing_dependency_count(&self, app: AppId, id: u64) -> usize {
        self.visible_dependencies(app, id)
            .filter(|&(child, _)| {
                self.detail(app, child)
                    .is_none_or(|r| r.detail_failed || r.subscription() != Some(true))
            })
            .count()
    }
}

fn caption(ui: &Ui, f: &Frame, y: &mut f32, text: &str) {
    let color = if f.is_steam_skin() {
        Color32::from_rgb(0xb8, 0xbc, 0xbf)
    } else {
        f.t.text_dim
    };
    let rect = paint::wrapped(ui.painter(), pos2(f.view.left() + f.pad, *y), text,
        w::font(19.0 * f.s), color, f.view.width() - 2.0 * f.pad, 3);
    *y += rect.height() + 14.0 * f.s;
}

fn ws_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    label: &str,
    hint: &str,
) -> super::Hit {
    if !f.is_steam_skin() {
        return compact_row(bp, ui, f, id, rect, icon, label, hint);
    }
    let s = f.s;
    let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
    let p = ui.painter();
    let r = paint::radius(4.0 * s);
    let (fill, ink, sub_ink, border) = if hit.focused {
        (
            Color32::WHITE,
            Color32::from_rgb(0x0e, 0x14, 0x1b),
            Color32::from_rgb(0x23, 0x26, 0x2e),
            Color32::WHITE,
        )
    } else {
        (
            Color32::from_rgb(0x23, 0x26, 0x2e),
            Color32::from_rgb(0xdc, 0xde, 0xdf),
            Color32::from_rgb(0x8b, 0x92, 0x9a),
            Color32::from_rgb(0x3d, 0x44, 0x50),
        )
    };
    p.rect_filled(rect, r, fill);
    p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
    let cy = rect.center().y;
    let icon_x = rect.left() + 18.0 * s;
    p.text(
        pos2(icon_x, cy),
        Align2::LEFT_CENTER,
        icon,
        w::font(19.0 * s),
        if hit.focused { ink } else { Color32::from_rgb(0x1a, 0x9f, 0xff) },
    );
    let hint_w = if hint.is_empty() {
        0.0
    } else {
        let hw = paint::text_width(p, hint, w::font_semibold(15.0 * s));
        paint::line(
            p,
            pos2(rect.right() - 16.0 * s, cy),
            Align2::RIGHT_CENTER,
            hint,
            w::font_semibold(15.0 * s),
            sub_ink,
            (rect.width() * 0.35).max(1.0),
        );
        hw + 24.0 * s
    };
    let text_x = icon_x + 30.0 * s;
    paint::line(
        p,
        pos2(text_x, cy),
        Align2::LEFT_CENTER,
        label,
        w::font_semibold(18.0 * s),
        ink,
        (rect.right() - text_x - hint_w - 16.0 * s).max(1.0),
    );
    hit
}

fn item_row_id(owner: SteamId, app: AppId, id: u64) -> Id {
    Id::unique(("ws-item", owner, app, id))
}

fn anchor_item(bp: &mut BigPicture, owner: SteamId, app: AppId, id: u64) {
    bp.focus.current = Some(item_row_id(owner, app, id));
    bp.focus.by_pointer = false;
}

fn open_dependency(bp: &mut BigPicture, link: DependencyLink, now: f64) {
    // Dependencies can form cycles. Keep a single detail page above the list.
    bp.workshop.dependency = Some(link);
    bp.replace_top(Page::Workshop(bp.workshop.owner, link.app, Some(link.child)), now);
}

fn finish_list(bp: &mut BigPicture, activated: Option<ListAnchor>, now: f64, height: f32) -> f32 {
    if let Some(anchor) = activated {
        bp.workshop.list_anchor = Some(anchor);
        bp.workshop.restore_on_list = true;
        anchor_item(bp, anchor.owner, anchor.app, anchor.item);
        bp.open(Page::Workshop(anchor.owner, anchor.app, Some(anchor.item)), now);
    }
    // The outer frame still clamps the outgoing list's scroller after open().
    height
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32,
                   owner: SteamId, app: AppId, selected: Option<u64>) -> f32 {
    let viewer = super::super::identity::viewer(&f.app.state);
    let allowed = bp.workshop.allows(f.app.demo, f.app.state.steam_id, owner, app);
    let access = access_state(f.app.exiting, f.app.demo, viewer, owner, app, allowed);
    if matches!(access, AccessState::Invalid | AccessState::AccountChanged) {
        bp.back(f.now);
        return 0.0;
    }
    let active = bp.active
        && ui.ctx().current_pass_index() == 0
        && ui.is_enabled()
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.focus.moved
        && super::super::handoff::focused(ui.ctx());
    let s = f.s;
    let (x, rw) = (f.view.left() + f.pad, f.view.width() - 2.0 * f.pad);
    let mut y = top + 20.0 * s;
    heading(ui, f, &mut y, t!("Workshop activity"));
    let row_h = (64.0 * s).max(44.0);
    let rect = |y| Rect::from_min_size(pos2(x, y), vec2(rw, row_h));
    let back_id = Id::unique(("ws-back", owner, app, selected));
    bp.preferred = Some(back_id);
    if ws_row(bp, ui, f, back_id, rect(y),
        icons::CARET_LEFT, t!("Back"), t!("Read only")).activated && active {
        if selected.is_some()
            && bp.workshop.list_anchor.is_some_and(|a| a.owner == owner && a.app == app)
        {
            bp.workshop.restore_on_list = true;
        }
        bp.back(f.now);
        ui.ctx().request_repaint();
        return 0.0;
    }
    y += row_h + (14.0 * s).max(8.0);
    if access == AccessState::Unauthenticated {
        caption(ui, f, &mut y, t!("Sign in to view Workshop activity."));
        return y - top + 24.0 * s;
    }
    caption(ui, f, &mut y, t!("Partial session history. Subscriptions and installed files have not been rechecked."));
    if let Some(notice) = connection_notice(&f.app.state.link) {
        caption(ui, f, &mut y, notice);
    }
    if bp.workshop.errors.get(&app) == Some(&true)
        || selected.and_then(|id| bp.workshop.detail(app, id)).is_some_and(|r| r.detail_failed)
    {
        caption(ui, f, &mut y, t!("Last Workshop check failed."));
    }
    if let Some(id) = selected {
        let dependency = bp.workshop.dependency_context(app, id);
        if let Some(item) = bp.workshop.detail(app, id) {
            let name = item.display_title(dependency.map_or("", |(_, name)| name));
            let header = format_detail_header(id, item.status(), name);
            let change_err = item.change_error_notice();
            let download = (item.subscription() != Some(false)).then_some(item.download).flatten();
            let related = bp.workshop.related_rows(app, id);
            let missing_deps = bp.workshop.missing_dependency_count(app, id);
            caption(ui, f, &mut y, &header);
            if let Some(err_notice) = change_err {
                caption(ui, f, &mut y, err_notice);
            }
            if let Some(ok) = download {
                caption(ui, f, &mut y, if ok { t!("Last download succeeded") } else { t!("Last download failed") });
            }
            if !related.is_empty() {
                if missing_deps > 0 {
                    caption(
                        ui,
                        f,
                        &mut y,
                        &t!("Required items: {total} ({missing} missing or unconfirmed).", total = related.len(), missing = missing_deps),
                    );
                } else {
                    caption(
                        ui,
                        f,
                        &mut y,
                        &t!("Required items: {total} (all confirmed subscribed).", total = related.len()),
                    );
                }
            }
            caption(ui, f, &mut y, t!("Known related items only. Missing dependencies cannot be verified."));
            for (child, name, state) in related {
                let bounds = rect(y);
                let key = Id::unique(("ws-related", owner, app, id, child));
                let row_text = format_detail_header(child, state, &name);
                if f.is_steam_skin() {
                    let hit = ws_row(bp, ui, f, key, bounds, icons::CUBE, &row_text, "");
                    if hit.activated && active {
                        open_dependency(bp, DependencyLink { app, parent: id, child }, f.now);
                        return 0.0;
                    }
                } else {
                    let hit = bp.focus.item(ui, key, bounds, ui.clip_rect(), Place::Page);
                    if hit.activated && active {
                        open_dependency(bp, DependencyLink { app, parent: id, child }, f.now);
                        return 0.0;
                    }
                    if hit.focused { bp.focus.ring_around(bounds, 8.0 * s); }
                    paint::wrapped(ui.painter(), pos2(bounds.left() + 10.0 * s, y + 6.0 * s),
                        &row_text, w::font(19.0 * s), f.t.accent,
                        bounds.width() - 20.0 * s, 2);
                }
                y += row_h + (8.0 * s).max(6.0);
            }
        } else if let Some((parent, name)) = dependency {
            caption(ui, f, &mut y, &format_detail_header(id, t!("Subscription unknown"), name));
            caption(ui, f, &mut y, &t!("Required by item #{parent}. No other details are cached.", parent = parent));
        } else {
            // Keep Back reachable on eviction but never echo a stale or foreign ID.
            caption(ui, f, &mut y, t!("No cached Workshop records."));
        }
    } else {
        bp.workshop.dependency = None;
        let ids = bp.workshop.listed_ids(app);
        let returning = bp.workshop.restore_on_list || (bp.slide < 0.0 && bp.page_since == f.now);
        let focused_vanished = bp.workshop.list_anchor.is_some_and(|a| {
            a.owner == owner && a.app == app
                && bp.focus.current == Some(item_row_id(owner, app, a.item))
                && !ids.contains(&a.item)
        });
        let reveal_focus = returning || focused_vanished;
        if reveal_focus {
            bp.workshop.restore_on_list = false;
            let target = resolve_list_target(owner, app, &ids, bp.workshop.list_anchor, back_id);
            bp.focus.current = Some(target);
            bp.focus.by_pointer = false;
            bp.preferred = Some(target);
        }
        if ids.is_empty() { caption(ui, f, &mut y, t!("No cached Workshop records.")); }
        let mut first_item = !reveal_focus;
        let mut activated = None;
        for &id in &ids {
            let Some((label, hint)) = bp.workshop.detail(app, id).map(|item| {
                (format_item_label(id, &item.title), item.summary())
            }) else { continue };
            let item_key = item_row_id(owner, app, id);
            if first_item {
                bp.preferred = Some(item_key);
                first_item = false;
            }
            let bounds = rect(y);
            let hit = ws_row(bp, ui, f, item_key, bounds, icons::CUBE, &label, hint);
            if hit.focused || (hit.activated && active) {
                let anchor = ListAnchor {
                    owner,
                    app,
                    item: id,
                    neighbor: adjacent_neighbor(&ids, id),
                };
                bp.workshop.list_anchor = Some(anchor);
                // The row may still be visible at pos while target would scroll it away.
                if reveal_focus {
                    bp.scroller("page").reveal(y - top, y - top + bounds.height(), f.view.height(), 12.0 * s);
                }
                if hit.activated && active {
                    activated = Some(anchor);
                }
            }
            y += row_h + (10.0 * s).max(6.0);
        }
        return finish_list(bp, activated, f.now, y - top + 24.0 * s);
    }
    y - top + 24.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::hub::{FileEntry, Item};

    fn file(id: u64, app_id: AppId) -> FileEntry {
        FileEntry { id, app_id, title: format!("项目 {id}"), ..Default::default() }
    }

    fn detail() -> Event {
        Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), subscribed: true,
            required: vec![file(7,11), file(0,11), file(8,11), file(8,11), file(9,12)],
            ..Default::default()
        }) })
    }

    #[test]
    fn detail_error_requires_an_observed_item_and_clears_on_success_or_rebind() {
        let mut h = History::default();
        let fail = |file_id| Event::Hub(Response::Item { file_id, language: "english".into(), result: Err("error".into()) });
        h.bind(41);
        h.event(&fail(7));
        assert!(h.items.get(&7).is_none());
        h.event(&detail());
        h.event(&fail(8));
        assert!(h.items.get(&8).is_none());
        h.event(&fail(7));
        assert!(h.detail(11, 7).unwrap().detail_failed);
        assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(true));
        assert!(h.detail(12, 7).is_none());
        h.event(&detail());
        assert!(!h.detail(11, 7).unwrap().detail_failed);
        h.event(&fail(7));
        h.bind(42);
        assert!(h.detail(11, 7).is_none());
    }

    #[test]
    fn observed_subscription_and_transfer_are_independent() {
        let mut history = History::default();
        history.event(&detail());
        assert!(!history.has(11));
        history.bind(41);
        history.event(&detail());
        history.bind(41);
        let row = history.items.get(&7).unwrap();
        assert_eq!(row.subscription(), Some(true));
        assert_eq!(row.related, vec![(8, "项目 8".into())]);
        assert_eq!(row.download, None);
        assert!(!history.has(12));
        history.event(&Event::WorkshopUnsubscribed { file_id: 7, result: Err("failed".into()) });
        assert_eq!(history.items.get(&7).unwrap().subscription(), Some(true));
        history.event(&Event::WorkshopUnsubscribed { file_id: 7, result: Ok(()) });
        history.event(&detail());
        assert_eq!(history.items.get(&7).unwrap().subscription(), Some(false));
        history.bind(42);
        assert!(!history.has(11));
    }

    #[test]
    fn unassigned_events_never_leak_into_another_game_or_login() {
        let mut h = History::default();
        h.bind(41);
        h.event(&Event::WorkshopSubscribed { file_id: 7, result: Ok(()) });
        assert!(!h.has(11));
        h.event(&detail());
        assert!(h.has(11));
        h.event(&Event::WorkshopSync { app_id: 12, result: Ok(client::workshop::Report {
            downloaded: vec![(7, "foreign".into())], failed: vec![],
        }) });
        assert_eq!(h.items.get(&7).unwrap().download, None);
        h.bind(0);
        h.bind(41);
        assert!(!h.has(11));
    }

    #[test]
    fn partial_report_is_not_a_subscription_list() {
        let mut history = History::default();
        history.bind(41);
        history.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![(7,"a".into())], failed: vec![(8,"b".into(),"error".into())],
        }) });
        let row = history.items.get(&7).unwrap();
        assert_eq!(row.subscription(), None);
        assert_eq!(row.download, Some(true));
        assert_eq!(history.items.get(&8).unwrap().download, Some(false));
        history.event(&Event::WorkshopSync { app_id: 11, result: Err("offline".into()) });
        assert_eq!(history.errors.get(&11), Some(&true));
        history.event(&Event::WorkshopSubscribed { file_id: 8, result: Ok(()) });
        assert_eq!(history.items.get(&8).unwrap().subscription(), Some(true));
        history.bind(0);
        assert!(!history.has(11));
    }

    #[test]
    fn navigation_scopes_filtered_game_dependencies_and_rejects_stale_items() {
        let mut h = History::default();
        h.bind(41);
        h.event(&detail());
        assert!(h.detail(11, 7).is_some());
        assert!(h.detail(12, 7).is_none());
        assert!(h.detail(11, 8).is_none());

        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "b".into(), "err".into())],
        }) });
        h.event(&Event::WorkshopSync { app_id: 12, result: Ok(client::workshop::Report {
            downloaded: vec![(20, "c".into())], failed: vec![],
        }) });
        assert_eq!(h.detail(11, 8).unwrap().summary(), t!("Last download failed"));
        assert!(h.detail(12, 20).is_some());
        assert!(h.detail(11, 20).is_none());

        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), banned: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 8).is_none());
        h.bind(42);
        assert!(h.detail(11, 7).is_none());
    }

    #[test]
    fn stale_errors_blocked_rows_unsubscribed_feedback_and_partial_titles() {
        let mut h = History::default();
        h.bind(41);

        // Clean empty sync must not create a ghost app; prior error clears on clean sync.
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report::default()) });
        assert!(!h.has(11));
        h.event(&Event::WorkshopSync { app_id: 11, result: Err("offline".into()) });
        assert!(h.has(11));
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report::default()) });
        assert!(!h.has(11));

        // Unsubscribing overrides stale download-failure summary without erasing record history.
        h.event(&detail());
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "b".into(), "err".into())],
        }) });
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Last download failed"));
        h.event(&Event::WorkshopUnsubscribed { file_id: 8, result: Ok(()) });
        assert_eq!(h.detail(11, 8).unwrap().summary(), t!("Unsubscribed"));
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Unsubscribed"));

        // Fresher child detail updates related row title; blank partial title preserves existing title.
        let mut renamed = file(8, 11);
        renamed.title = "Fresh Child".into();
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: renamed, subscribed: false, ..Default::default()
        }) }));
        assert_eq!(h.related_rows(11, 7)[0].1, "Fresh Child");
        let mut blank = file(8, 11);
        blank.title = "   ".into();
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: blank, subscribed: false, ..Default::default()
        }) }));
        assert_eq!(h.detail(11, 8).unwrap().title, "Fresh Child");

        // Banned child disappears from list & parent related rows and cannot be resurrected by sync/subscribe.
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), banned: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 8).is_none());
        assert_eq!(h.listed_ids(11), vec![7]);
        assert!(h.related_rows(11, 7).is_empty());
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![(8, "banned".into())], failed: vec![],
        }) });
        h.event(&Event::WorkshopSubscribed { file_id: 8, result: Ok(()) });
        assert!(h.detail(11, 8).is_none());
        assert_eq!(h.listed_ids(11), vec![7]);
        assert_eq!(format_item_label(8, ""), "#8");
        assert_eq!(format_detail_header(8, t!("Subscription unknown"), ""), format!("#8 · {}", t!("Subscription unknown")));
    }

    #[test]
    fn distinguishes_subscribed_downloaded_resubscribed_and_unsubscribed_rows() {
        let mut h = History::default();
        h.bind(41);
        h.event(&detail());
        // Item 9 downloaded via sync only (subscription still unknown, summary surfaces transfer outcome).
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![(9, "mod9".into())], failed: vec![(8, "mod8".into(), "unavailable".into())],
        }) });
        let downloaded_only = h.detail(11, 9).unwrap();
        assert_eq!(downloaded_only.subscription(), None);
        assert_eq!(downloaded_only.status(), t!("Subscription unknown"));
        assert_eq!(downloaded_only.summary(), t!("Last download succeeded"));

        // Unsubscribing moves item 8 to the bottom tier; re-subscribing clears stale pre-unsubscribe failure.
        h.event(&Event::WorkshopUnsubscribed { file_id: 8, result: Ok(()) });
        assert_eq!(h.listed_ids(11), vec![7, 9, 8]);
        assert_eq!(h.detail(11, 8).unwrap().summary(), t!("Unsubscribed"));

        h.event(&Event::WorkshopSubscribed { file_id: 8, result: Ok(()) });
        let resub = h.detail(11, 8).unwrap();
        assert_eq!(resub.subscription(), Some(true));
        assert_eq!(resub.download, None);
        assert_eq!(resub.summary(), t!("Subscribed"));
        assert_eq!(h.listed_ids(11), vec![7, 8, 9]);
    }

    #[test]
    fn missing_detail_recovery_and_reordered_results_stay_stable() {
        let mut h = History::default();
        h.bind(41);

        // Security/visibility guard stays intact while missing detail stays recoverable on-page.
        assert!(h.allows(false, 41, 41, 11));
        assert!(!h.allows(true, 41, 41, 11));
        assert!(!h.allows(false, 41, 42, 11));
        assert!(!h.allows(false, 41, 41, 0));
        assert!(h.detail(11, 77).is_none());

        // Reordered clean item response cannot resurrect a banned item within the same session.
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), banned: true, ..Default::default()
        }) }));
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), subscribed: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 8).is_none());

        // Preserve the dependency sort order from the server and fill duplicate blank titles.
        let blank_nine = || FileEntry { title: "  ".into(), ..file(9, 11) };
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), subscribed: true,
            required: vec![file(10, 11), blank_nine(), file(9, 11), file(8, 11)],
            ..Default::default()
        }) }));
        let rows: Vec<_> = h.related_rows(11, 7).into_iter().map(|(id, name, _)| (id, name)).collect();
        assert_eq!(rows, vec![(10, "项目 10".into()), (9, "项目 9".into())]);

        // A subsequent reorder changes order but preserves the cached display title.
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), subscribed: true,
            required: vec![blank_nine(), file(10, 11)],
            ..Default::default()
        }) }));
        let rows: Vec<_> = h.related_rows(11, 7).into_iter().map(|(id, name, _)| (id, name)).collect();
        assert_eq!(rows, vec![(9, "项目 9".into()), (10, "项目 10".into())]);
    }

    #[test]
    fn hidden_dependency_scrubs_cached_titles_and_does_not_hide_a_foreign_game() {
        let mut h = History::default();
        h.bind(41);
        h.event(&detail());
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 12), banned: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 7).is_some());
        assert_eq!(h.related_rows(11, 7).len(), 1);
        let mut hidden_child = file(8, 11);
        hidden_child.spoiler = true;
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 6, result: Ok(Item {
            entry: file(6, 11), required: vec![file(8, 11), hidden_child], ..Default::default()
        }) }));
        assert!(h.detail(11, 7).unwrap().related.is_empty());
        assert!(h.detail(11, 6).unwrap().related.is_empty());
        for id in 100..200 { h.hide(11, id); }
        assert!(h.related_rows(11, 7).is_empty());
        h.bind(42);
        assert!(!h.has(11));
        h.event(&detail());
        assert_eq!(h.related_rows(11, 7).len(), 1);
    }

    #[test]
    fn reconnect_cancel_and_demo_login_clear_stale_workshop_evidence() {
        let mut h = History::default();
        h.bind(41);
        h.event(&detail());
        h.event(&Event::WorkshopSync { app_id: 11, result: Err("offline".into()) });
        assert!(h.has(11));

        // Same-account reconnect via LoggedIn wipes stale records and errors.
        h.event(&Event::LoggedIn { steam_id: 41, account: "fixture".into() });
        assert!(!h.has(11));
        assert!(h.detail(11, 7).is_none());

        // Offline -> Online Link transition also retires pre-disconnect records.
        h.event(&detail());
        assert!(h.has(11));
        h.event(&Event::Link(client::Link::Offline));
        assert!(h.has(11));
        h.event(&Event::Link(client::Link::Online));
        assert!(!h.has(11));

        // LoginCancelled and ConnectionError clear history even before steam_id resets.
        h.event(&detail());
        h.event(&Event::LoginCancelled);
        assert!(!h.has(11));
        h.bind(41);
        h.event(&detail());
        h.event(&Event::ConnectionError { account: "fixture".into(), message: "drop".into(), offline_ready: true });
        assert!(!h.has(11));

        // Demo login cannot accumulate or expose Workshop records.
        h.event(&Event::LoggedIn { steam_id: 41, account: "demo".into() });
        h.event(&detail());
        assert!(!h.has(11));
    }

    #[test]
    fn uncached_dependency_opens_offline_without_creating_a_record_and_returns_to_list() {
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.event(&detail());
        bp.workshop.event(&Event::Link(client::Link::Offline));
        let list = Page::Workshop(41, 11, None);
        bp.open(list.clone(), 1.0);
        anchor_item(&mut bp, 41, 11, 7);
        bp.scroller("page").pos = 180.0;
        bp.open(Page::Workshop(41, 11, Some(7)), 2.0);

        let rows = bp.workshop.related_rows(11, 7);
        assert_eq!(rows, vec![(8, "项目 8".into(), t!("Details not cached"))]);
        open_dependency(&mut bp, DependencyLink { app: 11, parent: 7, child: rows[0].0 }, 3.0);
        assert_eq!(bp.page(), Page::Workshop(41, 11, Some(8)));
        assert_eq!(bp.workshop.dependency_context(11, 8), Some((7, "项目 8")));
        assert!(bp.workshop.detail(11, 8).is_none());
        assert_eq!(bp.workshop.listed_ids(11), vec![7]);

        bp.back(4.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(item_row_id(41, 11, 7)));
        assert_eq!(bp.scroller("page").pos, 180.0);
    }

    #[test]
    fn dependency_preview_rechecks_the_parent_and_child_visibility() {
        let mut h = History::default();
        h.bind(41);
        h.event(&detail());
        assert!(h.dependency_context(11, 8).is_none());
        h.dependency = Some(DependencyLink { app: 11, parent: 7, child: 8 });
        assert!(h.dependency_context(12, 8).is_none());
        assert!(h.dependency_context(11, 9).is_none());

        // The parent no longer lists this child, even though the page is still open.
        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), ..Default::default()
        }) }));
        assert!(h.dependency_context(11, 8).is_none());
        h.event(&detail());
        assert_eq!(h.dependency_context(11, 8), Some((7, "项目 8")));
        h.event(&Event::WorkshopSync { app_id: 12, result: Ok(client::workshop::Report {
            downloaded: vec![(8, "other game".into())], failed: vec![],
        }) });
        assert!(h.dependency_context(11, 8).is_none());
        assert!(h.related_rows(11, 7).is_empty());

        h.bind(42);
        h.event(&detail());
        assert!(h.dependency_context(11, 8).is_none());
        h.dependency = Some(DependencyLink { app: 11, parent: 7, child: 8 });
        h.items.retain(|id, _| *id != 7);
        assert!(h.dependency_context(11, 8).is_none());

        h.event(&detail());
        h.hide(11, 8);
        assert!(h.dependency_context(11, 8).is_none());
    }

    #[test]
    fn dependency_title_falls_back_for_sync_only_then_prefers_child_detail() {
        let mut h = History::default();
        h.bind(41);
        h.event(&detail());
        h.dependency = Some(DependencyLink { app: 11, parent: 7, child: 8 });
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "child".into(), "offline".into())],
        }) });
        let child = h.detail(11, 8).unwrap();
        assert_eq!(child.subscription(), None);
        assert_eq!(child.display_title(h.dependency_context(11, 8).unwrap().1), "项目 8");
        assert!(child.title.is_empty());
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Last download failed"));

        h.event(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: FileEntry { title: "Updated".into(), ..file(8, 11) }, subscribed: true, ..Default::default()
        }) }));
        let child = h.detail(11, 8).unwrap();
        assert_eq!(child.subscription(), Some(true));
        assert_eq!(child.display_title(h.dependency_context(11, 8).unwrap().1), "Updated");
        assert_eq!(h.related_rows(11, 7)[0].1, "Updated");
    }

    #[test]
    fn opening_detail_preserves_list_target_through_the_outgoing_frame_clamp() {
        let mut bp = BigPicture::default();
        let list = Page::Workshop(41, 11, None);
        bp.open(list.clone(), 1.0);
        let key = format!("{}/page", list.key());
        let sc = bp.scroller("page");
        sc.pos = 740.0;
        sc.target = 760.0;
        let anchor = ListAnchor { owner: 41, app: 11, item: 11, neighbor: Some(12) };
        let height = finish_list(&mut bp, Some(anchor), 2.0, 1800.0);
        assert_eq!(bp.page(), Page::Workshop(41, 11, Some(11)));
        // The renderer captured this key before drawing, even though the page changed.
        bp.scroll.get_mut(&key).unwrap().clamp(height, 600.0);
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(item_row_id(41, 11, 11)));
        assert!(bp.workshop.restore_on_list);
        let sc = bp.scroller("page");
        assert_eq!(sc.pos, 740.0);
        assert_eq!(sc.target, 760.0);
    }

    #[test]
    fn workshop_detail_return_restores_anchored_list_row_and_strips_bidi_titles() {
        let mut bp = BigPicture::default();
        let list = Page::Workshop(41, 11, None);
        bp.open(list.clone(), 1.0);
        bp.focus.current = Some(item_row_id(41, 11, 1));
        bp.focus.by_pointer = true;
        bp.scroller("page").pos = 180.0;
        anchor_item(&mut bp, 41, 11, 7);
        bp.open(Page::Workshop(41, 11, Some(7)), 2.0);
        bp.replace_top(Page::Workshop(41, 11, Some(8)), 3.0);
        bp.back(4.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(item_row_id(41, 11, 7)));
        assert!(!bp.focus.by_pointer);
        assert_eq!(bp.scroller("page").pos, 180.0);
        assert_eq!(title("\u{202e}\u{200f}\n\t "), "");
        assert_eq!(title(" \u{202a}Mod\u{202c} "), "Mod");
    }

    #[test]
    fn subscribe_and_unsubscribe_errors_surface_notices_without_mutating_state() {
        let mut h = History::default();
        h.bind(41);

        // Unobserved item error must not create a ghost entry.
        h.event(&Event::WorkshopSubscribed { file_id: 7, result: Err("timeout".into()) });
        assert!(h.detail(11, 7).is_none());

        // Observed subscribed item preserves state and surfaces unsubscribe failure.
        h.event(&detail());
        h.event(&Event::WorkshopUnsubscribed { file_id: 7, result: Err("denied".into()) });
        let row = h.detail(11, 7).unwrap();
        assert_eq!(row.subscription(), Some(true));
        assert_eq!(row.status(), t!("Subscribed"));
        assert_eq!(row.summary(), t!("Unsubscribe failed"));
        assert_eq!(
            row.change_error_notice(),
            Some(t!("Last unsubscribe request failed. Subscription state was not changed."))
        );

        // Successful unsubscribe clears the error notice cleanly.
        h.event(&Event::WorkshopUnsubscribed { file_id: 7, result: Ok(()) });
        let row = h.detail(11, 7).unwrap();
        assert_eq!(row.subscription(), Some(false));
        assert_eq!(row.summary(), t!("Unsubscribed"));
        assert_eq!(row.change_error_notice(), None);

        // Failed re-subscribe keeps Unsubscribed status and surfaces subscribe failure.
        h.event(&Event::WorkshopSubscribed { file_id: 7, result: Err("offline".into()) });
        let row = h.detail(11, 7).unwrap();
        assert_eq!(row.subscription(), Some(false));
        assert_eq!(row.summary(), t!("Subscribe failed"));
        assert_eq!(
            row.change_error_notice(),
            Some(t!("Last subscribe request failed. Subscription state was not changed."))
        );
    }

    #[test]
    fn access_and_connection_notices_handle_offline_and_unauthenticated_states() {
        assert_eq!(access_state(false, false, Some(41), 41, 11, true), AccessState::Ready);
        assert_eq!(access_state(false, false, None, 41, 11, false), AccessState::Unauthenticated);
        assert_eq!(access_state(false, true, Some(41), 41, 11, false), AccessState::Unauthenticated);
        assert_eq!(access_state(false, false, Some(42), 41, 11, false), AccessState::AccountChanged);
        assert_eq!(access_state(true, false, Some(41), 41, 11, true), AccessState::Invalid);
        assert_eq!(access_state(false, false, Some(41), 41, 0, false), AccessState::Invalid);

        assert_eq!(connection_notice(&client::Link::Online), None);
        assert_eq!(
            connection_notice(&client::Link::Offline),
            Some(t!("Offline. Showing cached Workshop records only."))
        );
        assert_eq!(
            connection_notice(&client::Link::Reconnecting { attempt: 2, retry_in: 5 }),
            Some(t!("Reconnecting. Workshop updates will resume when online."))
        );
    }

    #[test]
    fn list_focus_preservation_falls_back_to_neighbor_on_refresh_and_back_navigation() {
        let back = Id::unique(("ws-back", 41u64, 11u32, None::<u64>));
        let ids = vec![7, 8, 9];
        assert_eq!(adjacent_neighbor(&ids, 7), Some(8));
        assert_eq!(adjacent_neighbor(&ids, 8), Some(9));
        assert_eq!(adjacent_neighbor(&ids, 9), Some(8));
        assert_eq!(adjacent_neighbor(&[7], 7), None);

        let anchor = ListAnchor { owner: 41, app: 11, item: 8, neighbor: Some(9) };
        // Reordered list keeps exact focused item.
        assert_eq!(resolve_list_target(41, 11, &[9, 7, 8], Some(anchor), back), item_row_id(41, 11, 8));
        // Vanished item falls back to its recorded neighbor rather than jumping to top.
        assert_eq!(resolve_list_target(41, 11, &[7, 9], Some(anchor), back), item_row_id(41, 11, 9));
        // If both item and neighbor vanished, falls back to first remaining item.
        assert_eq!(resolve_list_target(41, 11, &[7], Some(anchor), back), item_row_id(41, 11, 7));
        // Empty list falls back cleanly to Back.
        assert_eq!(resolve_list_target(41, 11, &[], Some(anchor), back), back);
        // Foreign owner/app anchor is ignored.
        assert_eq!(resolve_list_target(42, 11, &[7, 9], Some(anchor), back), item_row_id(42, 11, 7));
    }

    #[test]
    fn missing_dependency_count_tracks_uncached_unsubscribed_and_subscribed_children() {
        let mut h = History::default();
        h.bind(41);
        h.event(&detail());
        // Child 8 is listed as required by item 7, but not cached yet -> missing.
        assert_eq!(h.missing_dependency_count(11, 7), 1);

        // Caching child 8 as subscribed satisfies the dependency.
        h.event(&Event::Hub(Response::Item {
            language: "english".into(),
            file_id: 8,
            result: Ok(Item { entry: file(8, 11), subscribed: true, ..Default::default() }),
        }));
        assert_eq!(h.missing_dependency_count(11, 7), 0);

        // Unsubscribing child 8 marks it missing again.
        h.event(&Event::WorkshopUnsubscribed { file_id: 8, result: Ok(()) });
        assert_eq!(h.missing_dependency_count(11, 7), 1);
    }

    #[test]
    fn language_switch_clears_stale_titles_and_ignores_pre_switch_item_responses() {
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.event(&Event::Hub(Response::Item {
            language: "english".into(),
            file_id: 7,
            result: Ok(Item {
                entry: FileEntry { title: "English Title".into(), ..file(7, 11) },
                subscribed: true,
                required: vec![FileEntry { title: "English Dep".into(), ..file(8, 11) }],
                ..Default::default()
            }),
        }));
        assert_eq!(h.detail(11, 7).unwrap().title, "English Title");
        assert_eq!(h.related_rows(11, 7)[0].1, "English Dep");

        // Switch UI language to schinese: stale localized titles are cleared.
        h.set_language("schinese");
        assert!(h.detail(11, 7).unwrap().title.is_empty());
        assert!(h.related_rows(11, 7)[0].1.is_empty());

        // Late pre-switch English reply is ignored.
        h.event(&Event::Hub(Response::Item {
            language: "english".into(),
            file_id: 7,
            result: Ok(Item {
                entry: FileEntry { title: "Late English".into(), ..file(7, 11) },
                subscribed: true,
                ..Default::default()
            }),
        }));
        assert!(h.detail(11, 7).unwrap().title.is_empty());

        // Fresh schinese reply populates the localized title cleanly.
        h.event(&Event::Hub(Response::Item {
            language: "schinese".into(),
            file_id: 7,
            result: Ok(Item {
                entry: FileEntry { title: "中文标题".into(), ..file(7, 11) },
                subscribed: true,
                required: vec![FileEntry { title: "中文依赖".into(), ..file(8, 11) }],
                ..Default::default()
            }),
        }));
        assert_eq!(h.detail(11, 7).unwrap().title, "中文标题");
        assert_eq!(h.related_rows(11, 7)[0].1, "中文依赖");
    }
}
