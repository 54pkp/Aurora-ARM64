//! Read-only session evidence. No catalog fetches, file scans, or mutations.
use super::{Place, BigPicture, Frame, Page, compact_row, heading, paint};
use client::{Event, hub::Response, read_cache::ReadCache};
use egui::{Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, SteamId};
use ui::{icons, widgets as w};

#[derive(Default)]
struct Record {
    app: AppId,
    title: String,
    related: Vec<(u64, String)>,
    // A missing time_subscribed is not proof of an unsubscribe.
    detail_subscribed: bool,
    change: Option<bool>,
    download: Option<bool>,
}

impl Record {
    fn subscription(&self) -> Option<bool> {
        self.change.or(self.detail_subscribed.then_some(true))
    }

    fn summary(&self) -> &'static str {
        if self.download == Some(false) { t!("Last download failed") } else { self.status() }
    }

    fn status(&self) -> &'static str {
        match self.subscription() {
            Some(true) => t!("Subscribed"),
            Some(false) => t!("Unsubscribed"),
            None => t!("Subscription unknown"),
        }
    }
}

#[derive(Default)]
pub(crate) struct History {
    owner: SteamId,
    items: ReadCache<u64, Record, 96>,
    errors: ReadCache<AppId, bool, 32>,
}

fn title(s: &str) -> String {
    s.trim().chars().filter(|c| !c.is_control()).take(96).collect()
}

impl History {
    pub(crate) fn bind(&mut self, owner: SteamId) {
        if self.owner != owner {
            *self = Self { owner, ..Default::default() };
        }
    }

    pub(crate) fn event(&mut self, event: &Event) {
        if self.owner == 0 { return; }
        match event {
            Event::Hub(Response::Item { file_id, result: Ok(item), .. }) => {
                let e = &item.entry;
                if *file_id == 0 || *file_id != e.id || e.app_id == 0 || item.file_type != 0 { return; }
                if item.banned || e.mature || e.spoiler {
                    self.items.retain(|id, _| id != file_id);
                    return;
                }
                let row = self.items.get_or_default(*file_id);
                if row.app != 0 && row.app != e.app_id { return; }
                row.app = e.app_id;
                row.title = title(&e.title);
                row.detail_subscribed = item.subscribed;
                row.related.clear();
                for child in &item.required {
                    if child.id == 0 || child.id == e.id || child.app_id != e.app_id || child.mature || child.spoiler
                        || row.related.iter().any(|(id, _)| *id == child.id) { continue; }
                    row.related.push((child.id, title(&child.title)));
                    if row.related.len() == 32 { break; }
                }
            }
            Event::WorkshopSubscribed { file_id, result: Ok(()) }
            | Event::WorkshopUnsubscribed { file_id, result: Ok(()) } if *file_id != 0 => {
                // These events carry no app id. Wait for a matching detail or report.
                self.items.get_or_default(*file_id).change = Some(matches!(event, Event::WorkshopSubscribed { .. }));
            }
            Event::WorkshopSync { app_id, result } if *app_id != 0 => {
                self.errors.insert(*app_id, result.is_err());
                if let Ok(report) = result {
                    // Reports omit unchanged items. They do not prove a subscription
                    // or a usable installation, and carry no title visibility flags.
                    for (id, ok) in report.downloaded.iter().map(|a| (a.0, true))
                        .chain(report.failed.iter().map(|a| (a.0, false))) {
                        if id == 0 { continue; }
                        let row = self.items.get_or_default(id);
                        if row.app != 0 && row.app != *app_id { continue; }
                        row.app = *app_id;
                        row.download = Some(ok);
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn has(&self, app: AppId) -> bool {
        self.errors.contains_key(&app) || self.items.values().any(|r| r.app == app)
    }

    fn detail(&self, app: AppId, id: u64) -> Option<&Record> {
        if app == 0 || id == 0 { return None; }
        self.items.get(&id).filter(|r| r.app == app)
    }
}

fn caption(ui: &Ui, f: &Frame, y: &mut f32, text: &str) {
    let rect = paint::wrapped(ui.painter(), pos2(f.view.left() + f.pad, *y), text,
        w::font(19.0 * f.s), f.t.text_dim, f.view.width() - 2.0 * f.pad, 3);
    *y += rect.height() + 14.0 * f.s;
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32,
                   owner: SteamId, app: AppId, selected: Option<u64>) -> f32 {
    if f.app.demo || owner == 0 || owner != f.app.state.steam_id || owner != bp.workshop.owner || app == 0
        || selected.is_some_and(|id| bp.workshop.detail(app, id).is_none()) {
        bp.back(f.now);
        return 0.0;
    }
    let s = f.s;
    let mut y = top + 20.0 * s;
    heading(ui, f, &mut y, t!("Workshop activity"));
    let rect = |y| Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(f.view.width() - 2.0 * f.pad, 64.0 * s));
    if compact_row(bp, ui, f, Id::unique(("ws-back", owner, app, selected)), rect(y),
        icons::CARET_LEFT, t!("Back"), t!("Read only")).activated {
        bp.back(f.now);
        return 0.0;
    }
    y += 78.0 * s;
    caption(ui, f, &mut y, t!("Partial session history. Subscriptions and installed files have not been rechecked."));
    if bp.workshop.errors.get(&app) == Some(&true) {
        caption(ui, f, &mut y, t!("Last Workshop check failed."));
    }
    if let Some(id) = selected {
        if let Some(item) = bp.workshop.detail(app, id) {
            caption(ui, f, &mut y, &format!("#{id} · {}  {}", item.status(), item.title));
            if let Some(ok) = item.download {
                caption(ui, f, &mut y, if ok { t!("Last download succeeded") } else { t!("Last download failed") });
            }
            caption(ui, f, &mut y, t!("Known related items only. Missing dependencies cannot be verified."));
            for (child, name) in &item.related {
                let cached = bp.workshop.detail(app, *child);
                let state = cached.map_or(t!("Subscription unknown"), Record::summary);
                let bounds = rect(y);
                let key = Id::unique(("ws-related", owner, app, id, child));
                let hit = bp.focus.item(ui, key, bounds, ui.clip_rect(), Place::Page);
                if hit.activated && cached.is_some() {
                    // Dependencies can form cycles. Keep a single detail page above the list.
                    let target = Page::Workshop(owner, app, Some(*child));
                    bp.replace_top(target, f.now);
                    return 0.0;
                }
                if hit.focused { bp.focus.ring_around(bounds, 8.0 * s); }
                paint::wrapped(ui.painter(), pos2(bounds.left() + 10.0 * s, y + 6.0 * s),
                    &format!("#{child} · {state}  {name}"), w::font(19.0 * s), if cached.is_some() { f.t.accent } else { f.t.text },
                    bounds.width() - 20.0 * s, 2);
                y += 72.0 * s;
            }
        }
    } else {
        let mut ids: Vec<_> = bp.workshop.items.iter().filter(|(_, r)| r.app == app)
            .map(|(&id, r)| (r.subscription() != Some(true), id)).collect();
        ids.sort_unstable();
        if ids.is_empty() { caption(ui, f, &mut y, t!("No cached Workshop records.")); }
        for (_, id) in ids {
            let Some(item) = bp.workshop.items.get(&id) else { continue };
            let label = format!("#{id}  {}", item.title);
            let hint = item.summary();
            if compact_row(bp, ui, f, Id::unique(("ws-item", owner, app, id)), rect(y),
                icons::CUBE, &label, hint).activated {
                bp.open(Page::Workshop(owner, app, Some(id)), f.now);
                return 0.0;
            }
            y += 74.0 * s;
        }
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
}
