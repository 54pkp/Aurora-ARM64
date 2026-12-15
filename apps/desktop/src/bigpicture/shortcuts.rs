//! Non-Steam games share the desktop library's local entries. Steam's list is
//! read only when the user asks to see it and no entries are preselected.

use super::paint::{self, Kind};
use super::screens::library_search::Query;
use super::screens::{apply_page_target, button, compact_row, empty, heading, library_search_box, page_target, with_library};
use super::{BigPicture, Frame, Page, Tab};
use egui::{Id, Rect, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use local::shortcuts::Shortcut;
use ui::icons;

struct Candidate {
    shortcut: Shortcut,
    name: String,
    added: bool,
    selected: bool,
}

pub(super) struct Picker {
    owner: u64,
    entries: Vec<Candidate>,
    previous_query: String,
}

impl Picker {
    fn new(owner: u64, shortcuts: Vec<(Shortcut, bool)>, previous_query: String) -> Self {
        let mut entries: Vec<_> = shortcuts.into_iter().map(|(shortcut, new)| Candidate {
            name: shortcut.display_name(),
            shortcut,
            added: !new,
            selected: false,
        }).collect();
        entries.sort_by_cached_key(|entry| (entry.added, entry.name.to_lowercase()));
        Self { owner, entries, previous_query }
    }

    fn selected(&self) -> impl Iterator<Item = &Shortcut> {
        self.entries.iter().filter(|e| e.selected && !e.added).map(|e| &e.shortcut)
    }

    fn select_visible(&mut self, query: &Query, selected: bool) {
        for entry in &mut self.entries {
            if !entry.added && entry.matches(query) {
                entry.selected = selected;
            }
        }
    }
}

impl Candidate {
    fn matches(&self, query: &Query) -> bool {
        query.matches(&self.name)
    }
}

pub(super) fn import_id() -> Id {
    Id::unique("bp-shortcut-import")
}

pub(super) fn open_picker(bp: &mut BigPicture, f: &mut Frame) {
    if f.app.demo || f.app.state.steam_id == 0 {
        f.actions.push(Action::Toast(t!("Sign in to import your Steam shortcuts.").into()));
        return;
    }
    let shortcuts = with_library(f.app, f.actions, |lib, ctx| lib.steam_shortcuts(ctx)).unwrap_or_default();
    bp.shortcut_picker = Some(Picker::new(f.app.state.steam_id, shortcuts, std::mem::take(&mut bp.library_query)));
    bp.library_search_open = false;
    bp.focus.current = None;
    *bp.scroller("page") = Default::default();
}

pub(super) fn close_picker(bp: &mut BigPicture) -> bool {
    let Some(picker) = bp.shortcut_picker.take() else { return false };
    bp.library_query = picker.previous_query;
    bp.library_search_open = false;
    bp.scroll.remove(&format!("{}/page", Page::Tab(Tab::Library).key()));
    if bp.page() == Page::Tab(Tab::Library) {
        bp.focus.current = Some(import_id());
    }
    true
}

pub(super) fn picker(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let mut picker = bp.shortcut_picker.take().expect("picker is open");
    if f.app.state.steam_id != picker.owner {
        bp.shortcut_picker = Some(picker);
        close_picker(bp);
        return 0.0;
    }
    if f.x && !bp.library_search_open {
        bp.focus.pause_frame();
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let mut y = top + 16.0 * s;
    heading(ui, f, &mut y, t!("Import from Steam"));

    let count = picker.selected().count();
    let confirm = t!("Import {n}", n = count);
    let query = Query::new(&bp.library_query);
    let mut x = left;
    let mut control = |bp: &mut BigPicture, key: &str, icon: &str, label: &str, kind: Kind| {
        if x > left && x + paint::pill_width(ui, true, label, s) > left + width {
            x = left;
            y += 82.0 * s;
        }
        let (r, hit) = button(bp, ui, f, Id::unique(("bp-pick", key)), pos2(x, y), 0.0, Some(icon), label, kind, None);
        x = r.right() + 14.0 * s;
        hit.activated
    };
    let go = control(bp, "import", icons::DOWNLOAD, &confirm, if count == 0 { Kind::Muted } else { Kind::Primary });
    let mut available = picker.entries.iter().filter(|e| !e.added && e.matches(&query)).peekable();
    if available.peek().is_some() {
        let all = available.all(|e| e.selected);
        let label = if all { t!("Deselect all") } else { t!("Select all") };
        if control(bp, "select", icons::CHECK, label, Kind::Secondary) {
            picker.select_visible(&query, !all);
            ui.ctx().request_repaint();
        }
    }
    let search = control(bp, "search", icons::SEARCH, t!("Filter"), Kind::Secondary);
    let cancel = control(bp, "cancel", icons::BACK, t!("Cancel"), Kind::Secondary);
    if search || f.x {
        bp.library_search_open = true;
        bp.osk.reset_focus();
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
    }
    if cancel || ((go || f.y) && count > 0 && !bp.library_search_open) {
        if !cancel {
            let picks = picker.selected().cloned().collect();
            with_library(f.app, f.actions, |lib, ctx| {
                let n = lib.import_shortcuts(picks);
                ctx.toast(t!("Imported {n} non-Steam games from Steam", n = n));
            });
        }
        bp.shortcut_picker = Some(picker);
        close_picker(bp);
        ui.ctx().request_repaint();
        return 0.0;
    }

    y = library_search_box(bp, ui, f, y + 94.0 * s);
    let cleared = bp.library_query.is_empty() && !query.is_empty();
    let mut visible = Vec::new();
    for (index, entry) in picker.entries.iter_mut().enumerate() {
        if !cleared && !entry.matches(&query) {
            continue;
        }
        let id = Id::unique(("bp-shortcut-pick", index));
        if visible.is_empty() {
            bp.preferred = Some(id);
        }
        let (icon, status) = if entry.added {
            (icons::CHECK, t!("Already imported"))
        } else if entry.selected {
            (icons::CHECK, t!("Selected"))
        } else if entry.shortcut.hidden {
            (icons::CIRCLE, t!("hidden in Steam"))
        } else {
            (icons::CIRCLE, t!("Select"))
        };
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 66.0 * s));
        if shortcut_hit(bp, ui, f, id, rect, icon, &entry.name, status) && !entry.added {
            entry.selected = !entry.selected;
            ui.ctx().request_repaint();
        }
        y += 76.0 * s;
        visible.push(id);
    }
    let jump = page_target(bp, f, 1, 76.0 * s, visible.iter().copied());
    apply_page_target(bp, jump);
    if bp.library_search_open {
        bp.focus.current = None;
    }
    if visible.is_empty() {
        bp.preferred = Some(if bp.library_query.is_empty() { Id::unique(("bp-pick", "search")) } else { Id::unique("bp-lib-clear") });
        let title = if picker.entries.is_empty() { t!("Steam has no non-Steam games for this account.") } else { t!("No matching games") };
        empty(bp, ui, f, y, icons::CONTROLLER, title, "", None);
        y += 340.0 * s;
    }
    bp.shortcut_picker = Some(picker);
    y - top + 30.0 * s
}

// Keep offscreen rows reachable without laying out their text.
fn shortcut_hit(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, rect: Rect, icon: &str, name: &str, status: &str) -> bool {
    if !ui.clip_rect().intersects(rect) {
        bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
        return false;
    }
    compact_row(bp, ui, f, id, rect, icon, name, status).activated
}

pub(super) fn matching_rows(bp: &BigPicture, f: &mut Frame) -> (Vec<crate::builtin::library::ShortcutRow>, bool) {
    let mut rows = with_library(f.app, f.actions, |lib, ctx| lib.shortcut_rows(ctx)).unwrap_or_default();
    let no_games = rows.is_empty();
    let query = Query::new(&bp.library_query);
    rows.retain(|g| query.matches(&g.name));
    rows.sort_by_cached_key(|g| g.name.to_lowercase());
    (rows, no_games)
}

pub(super) fn games(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    top: f32,
    mut y: f32,
    rows: Vec<crate::builtin::library::ShortcutRow>,
    no_games: bool,
) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    bp.preferred = Some(rows.first().map(|row| row.key).unwrap_or_else(|| if bp.library_query.is_empty() { import_id() } else { Id::unique("bp-lib-clear") }));

    if rows.is_empty() {
        let (title, body) = if no_games {
            (t!("No non-Steam games yet"), t!("Choose which shortcuts to import from Steam."))
        } else {
            (t!("No matching games"), t!("Try clearing the search filter."))
        };
        empty(bp, ui, f, y, icons::CONTROLLER, title, body, None);
        return y - top + 350.0 * s;
    }
    let jump = page_target(bp, f, 1, 86.0 * s, rows.iter().map(|row| row.key));
    for row in rows {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 76.0 * s));
        let (icon, status) = match (bp.in_game(), row.running) {
            (true, true) => (icons::PLAY, t!("Return to game")),
            (true, false) => (icons::LIST, t!("Current game menu")),
            (false, true) => (icons::CONTROLLER, t!("Running")),
            (false, false) => (icons::PLAY, t!("Play")),
        };
        let clicked = shortcut_hit(bp, ui, f, row.key, rect, icon, &row.name, status);
        if clicked && bp.in_game() {
            if row.running {
                bp.leave(ui.ctx());
            } else {
                bp.open_menu(f.now);
            }
        } else if clicked && !row.running {
            with_library(f.app, f.actions, |lib, ctx| {
                if let Err(error) = lib.request_shortcut(row.key, ui.ctx(), ctx) {
                    ctx.toast(error);
                }
            });
        }
        y += 86.0 * s;
    }
    apply_page_target(bp, jump);
    y - top + 30.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_search_selects_only_visible_new_shortcuts() {
        let sample = |name: &str, args: &str| Shortcut { name: name.into(), exe: "/sample".into(), launch_options: args.into(), ..Default::default() };
        let mut picker = Picker::new(
            1,
            vec![
                (sample("星河 Test", "one"), true),
                (sample("星河 Test", "two"), true),
                (sample("星河 Test", "existing"), false),
                (sample("星河", "other"), true),
            ],
            String::new(),
        );
        let query = Query::new("xh TEST");
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&query, true);
        assert_eq!(picker.selected().map(|s| s.launch_options.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        picker.select_visible(&query, false);
        assert_eq!(picker.selected().count(), 0);
    }

    #[test]
    fn shortcuts_require_explicit_selection_and_exclude_existing_games() {
        let shortcut = |name: &str| Shortcut { name: name.into(), exe: "/test".into(), ..Default::default() };
        let mut picker = Picker::new(10, vec![(shortcut("Added"), false), (shortcut("New"), true)], "old".into());
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new("added"), true);
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new("new"), true);
        assert_eq!(picker.selected().count(), 1);
        picker.select_visible(&Query::new(""), false);
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new(""), true);
        assert_eq!(picker.selected().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["New"]);
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.shortcut_picker = Some(picker);
        bp.library_query = "filter".into();
        bp.back(0.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert!(bp.shortcut_picker.is_none());
        assert_eq!(bp.library_query, "old");
    }
}
